//! What tests found, in the database. It holds to the rule that counts here by itself: nothing is confirmed without evidence.

use crate::assets::Asset;
use crate::findings::{hash, Check, Saved, Tried, Verdict};
use crate::targets::Pinned;
use misan_database::{random, Database, Error};

/// The steps never change once they were in use.
const STEPS: &[&str] = &["
    CREATE TABLE security_tests (
        id text PRIMARY KEY,
        began timestamptz NOT NULL DEFAULT now(),
        targets text NOT NULL
    );
    CREATE TABLE security_assets (
        test text NOT NULL REFERENCES security_tests,
        kind text NOT NULL CHECK (kind IN ('name', 'address', 'service', 'endpoint')),
        name text NOT NULL,
        parent_kind text,
        parent text,
        is_target boolean NOT NULL,
        found_by text NOT NULL,
        about text NOT NULL,
        place bigserial,
        PRIMARY KEY (test, kind, name),
        CHECK ((parent IS NULL) = (parent_kind IS NULL)),
        FOREIGN KEY (test, parent_kind, parent) REFERENCES security_assets (test, kind, name)
    );
    CREATE TABLE security_findings (
        id text PRIMARY KEY,
        test text NOT NULL REFERENCES security_tests,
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
        finding text NOT NULL REFERENCES security_findings,
        test text NOT NULL REFERENCES security_tests,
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
    pub fn begin(&self, list: &[Pinned]) -> Result<String, Error> {
        let (id, list) = (format!("T{}", random()), serde_json::to_string(list).unwrap_or_default());
        self.db.work(|w| w.run("INSERT INTO security_tests (id, targets) VALUES ($1, $2) ON CONFLICT DO NOTHING", &[&id, &list]))?;
        Ok(id)
    }

    /// Keeps these, parents first. What is there already stays as it is. Gives those that are new.
    pub fn assets(&self, test: &str, all: &[Asset], found_by: &str) -> Result<Vec<Asset>, Error> {
        self.db.work(|w| {
            // Read first, so that a second run of this after a break says the same as the first, unless that was saved.
            let known = w.rows("SELECT kind, name FROM security_assets WHERE test = $1", &[&test])?;
            let known: std::collections::HashSet<(String, String)> = known.iter().map(|r| (r.get(0), r.get(1))).collect();
            let mut new = vec![];
            for a in all {
                if known.contains(&(a.kind.into(), plain(&a.name))) {
                    continue;
                }
                let (parent_kind, parent) = a.parent.as_ref().map(|(k, n)| (*k, plain(n))).unzip();
                let sql = "INSERT INTO security_assets (test, kind, name, parent_kind, parent, is_target, found_by, about) \
                           VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING";
                if w.run(sql, &[&test, &a.kind, &plain(&a.name), &parent_kind, &parent, &a.is_target, &found_by, &plain(&a.about)])? > 0 {
                    new.push(a.clone());
                }
            }
            Ok(new)
        })
    }

    /// Name, kind, parent, whether it is a target, who found it, and what is said of it.
    #[allow(clippy::type_complexity)]
    pub fn all_assets(&self, test: &str) -> Result<Vec<(String, String, Option<String>, bool, String, String)>, Error> {
        let sql = "SELECT name, kind, parent, is_target, found_by, about FROM security_assets WHERE test = $1 ORDER BY place";
        let rows = self.db.look(|w| w.rows(sql, &[&test]))?;
        Ok(rows.iter().map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5))).collect())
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
