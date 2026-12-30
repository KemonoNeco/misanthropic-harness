//! What tests found, in the database. It holds to the rule that counts here by itself: nothing is confirmed without evidence.

use crate::assets::Asset;
use crate::findings::{hash, Check, Saved, Tried, Verdict};
use crate::targets::Frozen;
use misan_database::{random, Database, Error};
use misan_plugin_goals::{Kind, NewNode, NodeId, Pointer, State, Task, TaskId, What, Words};
use std::collections::HashMap;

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
"];

/// Where a test puts what it finds: the graph of its goal, and the node there that says that it was this test.
#[derive(Clone)]
pub struct Map {
    pub task: Task,
    pub node: NodeId,
    /// In the open mode, nothing that is found lies outside.
    pub open: bool,
}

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
    pub fn begin(&self, task: Task, list: &Frozen, open: bool) -> Result<(String, Map), Error> {
        let names = list.targets.iter().map(|p| p.target.to_string()).chain(list.ports.iter().map(|p| p.ports.to_string()));
        let names = names.collect::<Vec<_>>().join(", ");
        let (id, list, of) = (format!("T{}", random()), serde_json::to_string(list).unwrap_or_default(), task.id().0);
        self.db.work(|w| w.run("INSERT INTO security_tests (id, task, targets) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING", &[&id, &of, &list]))?;
        // The names in the map are those that targets and others gave.
        let text = if open {
            format!("The security test {id} begins with these: {names}. It may follow what it finds to other hosts, as far as the user's permission \
                     reaches: what belongs to others, such as a service that many use, is not for it. What it finds is in the map.")
        } else {
            format!("The security test {id} may reach these and nothing else: {names}. What it finds is in the map.")
        };
        let node = task.add(&NewNode { from_others: true, ..NewNode::new(&format!("security test {id}"), Kind::Fact, &text) })?;
        Ok((id, Map { task, node, open }))
    }

    /// Puts these into the map of the goal, parents first. Gives those that are new.
    pub fn assets(&self, map: &Map, all: &[Asset], by: &str) -> Result<Vec<Asset>, Error> {
        let all: Vec<Asset> = all.iter().map(|a| Asset { name: plain(&a.name), parent: a.parent.as_ref().map(|(k, n)| (*k, plain(n))), ..a.clone() }).collect();
        let new = map.task.finds(map.node, &all.iter().map(|a| a.find(map.open)).collect::<Vec<_>>())?;
        let id = map.task.id().0;
        self.db.work(|w| {
            for a in &all {
                let sql = "INSERT INTO security_notes AS n (task, kind, name, by, about) VALUES ($1, $2, $3, $4, $5)
                           ON CONFLICT (task, kind, name) DO UPDATE SET about = excluded.about WHERE n.about = ''";
                w.run(sql, &[&id, &a.kind, &a.name, &by, &plain(&a.about)])?;
            }
            Ok(())
        })?;
        Ok(new.into_iter().map(|n| all[n].clone()).collect())
    }

    /// What was said of the things of a goal, by kind and name: who found it, and the words.
    pub fn notes(&self, task: TaskId) -> Result<HashMap<(String, String), (String, String)>, Error> {
        let rows = self.db.look(|w| w.rows("SELECT kind, name, by, about FROM security_notes WHERE task = $1", &[&task.0]))?;
        Ok(rows.iter().map(|r| ((r.get(0), r.get(1)), (r.get(2), r.get(3)))).collect())
    }

    /// Says in the graph of the goal what came of a finding. `there` is what it is about, with the checksum of its evidence. One that is gone
    /// still counts, since it was seen once.
    pub fn tells(&self, map: &Map, f: &Finding, there: Pointer) -> Result<(), Error> {
        let text = format!("Finding {} ({}): {}", f.id, f.severity, f.title);
        let goals: Vec<_> = map.task.view().graph()?.nodes.into_iter().filter(|n| n.kind == Kind::Goal && n.state == State::Open).collect();
        let links = if let [one] = goals.as_slice() { vec![(What::Supports, one.id)] } else { vec![] };
        let new = NewNode { from_others: true, links, things: vec![there.clone()], ..NewNode::new(&format!("finding {}", f.id), Kind::Fact, &text) };
        let node = map.task.add(&new)?;
        map.task.about(node, &[there])?;
        let why = match f.state.as_str() {
            "confirmed" => "The harness sent its request and saw it.",
            "gone" => "It was there, and is gone at the last retest.",
            _ => return Ok(()),
        };
        map.task.set(node, State::Counts, Words { text: why.into(), from_others: true, folders: vec![] })
    }

    /// Keeps what the agent proposes, and what came of the harness's own try. Only one that is there makes it confirmed. Gives its number.
    #[allow(clippy::too_many_arguments)]
    pub fn propose(&self, test: &str, title: &str, severity: &str, about: &str, request: &Saved, check: &Check, changes: bool, tried: &Tried) -> Result<String, Error> {
        let id = format!("F{}", &random()[..10]);
        let (request, check) = (serde_json::to_string(request).unwrap_or_default(), serde_json::to_string(check).unwrap_or_default());
        let number = random();
        self.db.work(|w| {
            let sql = "INSERT INTO security_findings (id, test, title, severity, about, request, looks_for, changes, state) \
                       VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'proposed') ON CONFLICT DO NOTHING";
            w.run(sql, &[&id, &test, &plain(title), &severity, &plain(about), &request, &check, &changes])?;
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
