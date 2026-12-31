//! What tests found, in the database. It holds to the rule that counts here by itself: nothing is confirmed without evidence.

use crate::assets::{Asset, NAME};
use crate::findings::{hash, Check, Saved, Tried, Verdict};
use crate::targets::Frozen;
use misan_database::{random, Database, Error};
use misan_harness::evidence::{Evidence, Shown};
use misan_plugin_goals::{Kind, NewNode, NodeId, Pointer, State, Task, TaskId, What, Words};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

/// The steps never change once they were in use.
const STEPS: &[&str] = &["
    CREATE TABLE security_tests (
        id text PRIMARY KEY,
        task bigint NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        began timestamptz NOT NULL DEFAULT now(),
        targets text NOT NULL
    );
    -- What was said of a thing that a test found. The thing itself, and what led to it, is in the map of the goal.
    CREATE TABLE security_notes (
        task bigint NOT NULL,
        kind text NOT NULL,
        name text NOT NULL,
        by text NOT NULL,
        about text NOT NULL,
        PRIMARY KEY (task, kind, name),
        FOREIGN KEY (task, kind, name) REFERENCES goal_things (task, what, name) ON DELETE CASCADE
    );
    CREATE TABLE security_findings (
        id text PRIMARY KEY,
        test text NOT NULL REFERENCES security_tests ON DELETE CASCADE,
        place bigserial,
        title text NOT NULL,
        severity text NOT NULL CHECK (severity IN ('info', 'low', 'medium', 'high', 'critical')),
        about text NOT NULL,
        request text NOT NULL,
        looks_for text NOT NULL,
        changes boolean NOT NULL,
        state text NOT NULL CHECK (state IN ('proposed', 'confirmed', 'gone')),
        proof text,
        proof_verdict text,
        CHECK (state = 'proposed' OR (proof IS NOT NULL AND proof_verdict IS NOT NULL AND proof_verdict = 'there'))
    );
    CREATE TABLE security_tries (
        id text PRIMARY KEY,
        finding text NOT NULL REFERENCES security_findings ON DELETE CASCADE,
        -- Of a goal that was deleted, nothing says any more that it tried this. The evidence stays with the finding.
        test text REFERENCES security_tests ON DELETE SET NULL,
        place bigserial,
        at timestamptz NOT NULL DEFAULT now(),
        verdict text NOT NULL CHECK (verdict IN ('there', 'gone', 'unclear')),
        why text NOT NULL,
        note text,
        evidence text,
        hash text,
        UNIQUE (id, finding, verdict),
        CHECK (verdict = 'unclear' OR (evidence IS NOT NULL AND hash IS NOT NULL)),
        CHECK (evidence IS NULL OR (hash IS NOT NULL AND hash = encode(sha256(convert_to(evidence, 'UTF8')), 'hex')))
    );
    ALTER TABLE security_findings ADD FOREIGN KEY (proof, id, proof_verdict) REFERENCES security_tries (id, finding, verdict);
", "
    -- The session in which the agent proposed it, so that the same agent can name it as evidence later.
    ALTER TABLE security_findings ADD COLUMN session text NOT NULL DEFAULT '';
"];

/// Where a test puts what it finds: the graph of its goal, and the node there that says that it was this test.
#[derive(Clone)]
pub struct Map {
    pub task: Task,
    pub node: NodeId,
    /// Where the texts of a test count as read, since they are by targets and from no other folder. Without one, nobody would know where they are
    /// from, and then no model gets them.
    pub folder: PathBuf,
}

/// By kind and name of a thing: who found it, and what was said of it.
pub type Notes = HashMap<(String, String), (String, String)>;

/// The findings of one test, or of all that were made for the same targets. Every call blocks.
#[derive(Clone)]
pub struct Records {
    db: Database,
}

/// What is saved of a finding.
#[derive(Clone, Debug)]
pub struct Finding {
    pub id: String,
    pub title: String,
    pub severity: String,
    pub about: String,
    pub request: String,
    pub looks_for: String,
    pub changes: bool,
    pub state: String,
}

/// One time that the harness sent the request of a finding.
#[derive(Clone, Debug)]
pub struct Try {
    pub finding: String,
    pub at: String,
    pub verdict: String,
    pub why: String,
    /// What was said about this retest, such as what was repaired.
    pub note: Option<String>,
    pub evidence: Option<String>,
    pub hash: Option<String>,
}

/// The database takes no character with the number 0.
fn plain(text: &str) -> String {
    text.replace('\0', "\u{fffd}")
}

/// Who found a domain that nobody named.
const BELOW: &str = "a name below it";

const FINDING: &str = "id, title, severity, about, request, looks_for, changes, state";

impl Records {
    pub fn open(db: Database) -> Result<Records, Error> {
        db.migrate("security", STEPS)?;
        Ok(Records { db })
    }

    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Notes a test with its frozen list, and gives its number.
    pub fn begin(&self, task: Task, list: &Frozen) -> Result<(String, Map), Error> {
        let names = list.names();
        let (id, list, of) = (format!("T{}", random()), serde_json::to_string(list).unwrap_or_default(), task.id().0);
        self.db.work(|w| w.run("INSERT INTO security_tests (id, task, targets) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING", &[&id, &of, &list]))?;
        // The names in the map are those that targets and others gave.
        let text = format!("The security test {id} may reach these and nothing else: {names}. What it finds is in the map.");
        let folder = PathBuf::from(task.view().info()?.project);
        let node = task.add(&NewNode { from_others: true, folders: vec![folder.clone()], ..NewNode::new(&format!("security test {id}"), Kind::Fact, &text) })?;
        Ok((id, Map { task, node, folder }))
    }

    /// Puts these into the map of the goal, parents first. Gives those that are new, also a domain that was only there for a name below it so far.
    pub fn assets(&self, map: &Map, all: &[Asset], by: &str) -> Result<Vec<Asset>, Error> {
        let all: Vec<Asset> = all.iter().map(|a| Asset { name: plain(&a.name), parent: a.parent.as_ref().map(|(k, n)| (*k, plain(n))), ..a.clone() }).collect();
        let new = map.task.finds(map.node, &all.iter().map(Asset::find).collect::<Vec<_>>())?;
        let (id, mut named) = (map.task.id().0, BTreeSet::new());
        self.db.work(|w| {
            let only: BTreeSet<String> = w.rows("SELECT name FROM security_notes WHERE task = $1 AND by = $2", &[&id, &BELOW])?.iter().map(|r| r.get(0)).collect();
            named = (0..all.len()).filter(|n| all[*n].kind == NAME && !all[*n].is_derived && only.contains(&all[*n].name)).collect();
            for a in &all {
                let sql = "INSERT INTO security_notes AS n (task, kind, name, by, about) VALUES ($1, $2, $3, $4, $5)
                           ON CONFLICT (task, kind, name) DO UPDATE SET about = CASE WHEN n.about = '' THEN excluded.about ELSE n.about END,
                               by = CASE WHEN n.by = $6 THEN excluded.by ELSE n.by END WHERE n.about = '' OR n.by = $6";
                w.run(sql, &[&id, &a.kind, &a.name, &if a.is_derived { BELOW } else { by }, &plain(&a.about), &BELOW])?;
            }
            Ok(())
        })?;
        named.extend(new);
        Ok(named.into_iter().map(|n| all[n].clone()).collect())
    }

    /// The domains that nobody named, and that are only there to hold the names below them.
    pub fn derived(&self, task: TaskId) -> Result<BTreeSet<String>, Error> {
        let all = self.notes(task)?.into_iter().filter(|((kind, _), (by, _))| kind == NAME && by == BELOW);
        Ok(all.map(|((_, name), _)| name).collect())
    }

    /// What was said of the things of a goal, by kind and name: who found it, and the words.
    pub fn notes(&self, task: TaskId) -> Result<Notes, Error> {
        let rows = self.db.look(|w| w.rows("SELECT kind, name, by, about FROM security_notes WHERE task = $1", &[&task.0]))?;
        Ok(rows.iter().map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3)))).collect())
    }

    /// Says in the graph of the goal what came of a finding. `there` is what it is about, with the checksum of its evidence. One that is gone
    /// still counts, since it was seen once.
    pub fn tells(&self, map: &Map, f: &Finding, there: Pointer) -> Result<(), Error> {
        let text = format!("Finding {} ({}): {}", f.id, f.severity, f.title);
        let goals: Vec<_> = map.task.view().graph()?.nodes.into_iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open).collect();
        let links = if let [one] = goals.as_slice() { vec![(What::Supports, one.id)] } else { vec![] };
        let new = NewNode { from_others: true, folders: vec![map.folder.clone()], links, things: vec![there.clone()], ..NewNode::new(&format!("finding {}", f.id), Kind::Fact, &text) };
        let node = map.task.add(&new)?;
        map.task.about(node, &[there])?;
        let why = match f.state.as_str() {
            "confirmed" => "The harness sent its request and saw it.",
            "gone" => "It was there, and is gone at the last retest.",
            _ => return Ok(()),
        };
        map.task.set(node, State::Counts, Words { text: why.into(), from_others: true, folders: vec![map.folder.clone()] })
    }

    /// Keeps what the agent proposes, and what came of the harness's own try. Only one that is there makes it confirmed. Gives its number.
    #[allow(clippy::too_many_arguments)]
    pub fn propose(&self, test: &str, session: &str, title: &str, severity: &str, about: &str, request: &Saved, check: &Check, changes: bool, tried: &Tried) -> Result<String, Error> {
        let id = format!("F{}", &random()[..10]);
        let (request, check) = (serde_json::to_string(request).unwrap_or_default(), serde_json::to_string(check).unwrap_or_default());
        let number = random();
        self.db.work(|w| {
            let sql = "INSERT INTO security_findings (id, test, title, severity, about, request, looks_for, changes, state, session) \
                       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'proposed', $9) ON CONFLICT DO NOTHING";
            w.run(sql, &[&id, &test, &plain(title), &severity, &plain(about), &request, &check, &changes, &session])?;
            tried_it(w, &number, &id, test, tried, None)
        })?;
        Ok(id)
    }

    /// Keeps what came of another try of the same request.
    pub fn retest(&self, test: &str, finding: &str, tried: &Tried, note: Option<&str>) -> Result<(), Error> {
        let number = random();
        self.db.work(|w| tried_it(w, &number, finding, test, tried, note))
    }

    pub fn finding(&self, id: &str) -> Result<Option<Finding>, Error> {
        let sql = format!("SELECT {FINDING} FROM security_findings WHERE id = $1");
        Ok(self.db.look(|w| w.rows(&sql, &[&id]))?.first().map(finding))
    }

    /// Of all tests.
    pub fn all(&self) -> Result<Vec<Finding>, Error> {
        let sql = format!("SELECT {FINDING} FROM security_findings ORDER BY place");
        Ok(self.db.look(|w| w.rows(&sql, &[]))?.iter().map(finding).collect())
    }

    /// Those that this test made or tried again.
    pub fn findings(&self, test: &str) -> Result<Vec<Finding>, Error> {
        let sql = format!(
            "SELECT {FINDING} FROM security_findings WHERE test = $1 OR id IN (SELECT finding FROM security_tries WHERE test = $1) ORDER BY place"
        );
        Ok(self.db.look(|w| w.rows(&sql, &[&test]))?.iter().map(finding).collect())
    }

    /// All tries of a finding, the first one first.
    pub fn tries(&self, finding: &str) -> Result<Vec<Try>, Error> {
        let sql = "SELECT finding, to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI') || ' UTC', verdict, why, evidence, hash, note \
                   FROM security_tries WHERE finding = $1 ORDER BY place";
        let rows = self.db.look(|w| w.rows(sql, &[&finding]))?;
        Ok(rows.iter().map(|r| Try { finding: r.get(0), at: r.get(1), verdict: r.get(2), why: r.get(3), evidence: r.get(4), hash: r.get(5), note: r.get(6) }).collect())
    }
}

/// Findings that the harness confirmed, for whatever rests on them, such as a fact of a goal. None is thrown away by its age, so nothing has to be
/// held for that. A finding goes with its own goal, and then proves nothing any more.
impl Evidence for Records {
    fn what(&self) -> &str {
        "finding"
    }

    fn newest(&self, session: &str, most: usize) -> Result<Vec<(String, String)>, String> {
        let sql = format!("SELECT {FINDING} FROM security_findings WHERE session = $1 AND state = 'confirmed' ORDER BY place DESC LIMIT $2");
        let most = i64::try_from(most).unwrap_or(i64::MAX);
        let rows = self.db.look(|w| w.rows(&sql, &[&session, &most])).map_err(|e| e.to_string())?;
        Ok(rows.iter().map(finding).map(|f| (f.id.clone(), in_line(&f))).collect())
    }

    fn keep(&self, id: &str, goal: &str) -> Result<String, String> {
        self.check(id, goal).map(|s| s.sha256)
    }

    fn check(&self, id: &str, _: &str) -> Result<Shown, String> {
        let sql = format!("SELECT {FINDING} FROM security_findings WHERE starts_with(id, $1) ORDER BY place LIMIT 2");
        let sql_of = "SELECT g.project, f.session FROM security_findings f JOIN security_tests t ON t.id = f.test JOIN goal_tasks g ON g.id = t.task WHERE f.id = $1";
        let id = id.trim();
        let found = self.db.look(|w| w.rows(&sql, &[&id])).map_err(|e| e.to_string())?;
        let f = match found.as_slice() {
            _ if id.is_empty() => return Err("Name a finding.".into()),
            [one] => finding(one),
            [] => return Err(format!("There is no finding {id}.")),
            _ => return Err(format!("Several findings begin with {id}. Give more of it.")),
        };
        match f.state.as_str() {
            "confirmed" => {}
            "gone" => return Err(format!("Finding {} was gone at its last retest.", f.id)),
            _ => return Err(format!("Finding {} was never confirmed by the harness.", f.id)),
        }
        let rows = self.db.look(|w| w.rows(sql_of, &[&f.id])).map_err(|e| e.to_string())?;
        // What it claims and not its last answer, which can differ each time that it is there.
        let sha256 = hash(&serde_json::json!([f.id, f.title, f.severity, f.request, f.looks_for]).to_string());
        let folders = rows.iter().map(|r| PathBuf::from(r.get::<_, String>(0))).collect();
        let session = rows.first().map(|r| r.get::<_, String>(1)).filter(|s| !s.is_empty());
        Ok(Shown { line: in_line(&f), id: f.id, sha256, from_others: true, folders, session })
    }

    fn release(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn in_line(f: &Finding) -> String {
    let title: String = f.title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!("{} ({}, {}): {title}", f.id, f.severity, f.state)
}

fn finding(r: &misan_database::Row) -> Finding {
    Finding {
        id: r.get(0),
        title: r.get(1),
        severity: r.get(2),
        about: r.get(3),
        request: r.get(4),
        looks_for: r.get(5),
        changes: r.get(6),
        state: r.get(7),
    }
}

/// Doing it twice with the same number is the same as once.
fn tried_it(w: &mut misan_database::Work, number: &str, finding: &str, test: &str, tried: &Tried, note: Option<&str>) -> Result<(), Error> {
    let hash = tried.evidence.as_deref().map(hash);
    let sql = "INSERT INTO security_tries (id, finding, test, verdict, why, evidence, hash, note) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING";
    w.run(sql, &[&number, &finding, &test, &tried.verdict.word(), &plain(&tried.why), &tried.evidence, &hash, &note.map(plain)])?;
    match tried.verdict {
        Verdict::There => {
            let sql = "UPDATE security_findings SET state = 'confirmed', proof = $2, proof_verdict = 'there' WHERE id = $1";
            w.run(sql, &[&finding, &number])?;
        }
        // One that was never there can't be gone, and the last proof that it was stays.
        Verdict::Gone => _ = w.run("UPDATE security_findings SET state = 'gone' WHERE id = $1 AND state = 'confirmed'", &[&finding])?,
        Verdict::Unclear => {}
    }
    Ok(())
}
