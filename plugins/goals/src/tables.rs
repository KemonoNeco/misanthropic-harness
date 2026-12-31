//! The tables of goals. Each entry is a step that was once in use, so from the first release on, changes come as new ones.
//!
//! The database itself refuses what no program may do, whatever goes wrong in one:
//! - a state that a kind of node doesn't have,
//! - a link or evidence that leads to another task, since each names its task beside the node,
//! - any change to the graph of a task that has ended, and to the proof of a goal.
//!
//! Nothing is kept of the values of columns with text (`SET STATISTICS 0`), since it would stay when they are deleted.

/// All tables that hold text of a task, and so are written anew after one was deleted.
pub(crate) const TEXTS: [&str; 19] = [
    "goal_tasks", "goal_nodes", "goal_links", "goal_proofs", "goal_calls", "goal_evidence", "goal_results", "goal_things",
    "goal_about", "goal_frozen", "goal_limits", "goal_claims", "goal_events", "goal_seen", "goal_workers",
    "goal_limit_files", "goal_heard", "goal_ties", "goal_brought",
];

pub(crate) const STEPS: &[&str] = &["
    -- `budget_` columns are what the user allows, `rounds`, `tokens` and `seconds` what was used of it (see `goal_meters`).
    CREATE TABLE goal_tasks(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, by TEXT NOT NULL UNIQUE CHECK (octet_length(by) BETWEEN 1 AND 200),
        project TEXT NOT NULL, title TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'waiting' CHECK (state IN
            ('waiting', 'running', 'paused', 'done', 'blocked', 'needs_user', 'out_of_budget', 'stopped')),
        why TEXT NOT NULL DEFAULT '',
        budget_rounds BIGINT NOT NULL CHECK (budget_rounds > 0), budget_tokens BIGINT NOT NULL CHECK (budget_tokens > 0),
        budget_seconds BIGINT NOT NULL CHECK (budget_seconds > 0),
        rounds BIGINT NOT NULL DEFAULT 0, tokens BIGINT NOT NULL DEFAULT 0, seconds BIGINT NOT NULL DEFAULT 0,
        wrapped BOOLEAN NOT NULL DEFAULT FALSE,
        -- How often something ran that may have changed a file. What proves a goal has to have the number of now.
        -- `by_checks` of them were by checks of the harness, so nobody did something about a failure with them.
        changes BIGINT NOT NULL DEFAULT 0, by_checks BIGINT NOT NULL DEFAULT 0,
        reads BIGINT[] NOT NULL DEFAULT '{}',
        -- What was declined or blocked in its sessions, for those that come later.
        refused TEXT NOT NULL DEFAULT '',
        frozen TEXT[] NOT NULL DEFAULT '{}',
        todo TEXT NOT NULL DEFAULT '', todo_from_others BOOLEAN NOT NULL DEFAULT FALSE, todo_folders TEXT[] NOT NULL DEFAULT '{}',
        made TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(), began TIMESTAMPTZ, ended TIMESTAMPTZ
    );

    CREATE TABLE goal_nodes(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        by TEXT NOT NULL CHECK (octet_length(by) BETWEEN 1 AND 200), kind TEXT NOT NULL, state TEXT NOT NULL,
        text TEXT NOT NULL, why TEXT NOT NULL DEFAULT '',
        from_others BOOLEAN NOT NULL DEFAULT FALSE, folders TEXT[] NOT NULL DEFAULT '{}', session TEXT,
        made TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(), changed TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
        UNIQUE(task, id), UNIQUE(task, by),
        CONSTRAINT goal_nodes_state CHECK ((kind, state) IN (
            ('goal', 'open'), ('goal', 'proven'), ('goal', 'dropped'),
            ('criterion', 'open'), ('criterion', 'proven'), ('criterion', 'dropped'),
            ('item', 'open'), ('item', 'claimed'), ('item', 'reported'), ('item', 'done'), ('item', 'blocked'),
            ('item', 'out_of_steps'), ('item', 'stopped'), ('item', 'dropped'),
            ('fact', 'reported'), ('fact', 'counts'), ('fact', 'turned_down'), ('fact', 'withdrawn'),
            ('hint', 'open'), ('hint', 'used'), ('hint', 'withdrawn'),
            ('digest', 'kept')))
    );
    CREATE INDEX goal_nodes_open ON goal_nodes(task, id) WHERE kind = 'item' AND state = 'open';

    CREATE TABLE goal_links(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, from_id BIGINT NOT NULL, to_id BIGINT NOT NULL,
        what TEXT NOT NULL CHECK (what IN ('part_of', 'supports', 'about', 'replaces', 'digests')),
        PRIMARY KEY(task, from_id, to_id, what), CHECK (from_id <> to_id),
        FOREIGN KEY(task, from_id) REFERENCES goal_nodes(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, to_id) REFERENCES goal_nodes(task, id) ON DELETE CASCADE
    );

    CREATE TABLE goal_proofs(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        node BIGINT NOT NULL, kind TEXT NOT NULL CHECK (kind IN ('check', 'measure', 'look', 'judged')),
        tool TEXT, command TEXT, seconds BIGINT, pattern TEXT, percent BIGINT,
        set_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(), UNIQUE(task, node), UNIQUE(task, id),
        FOREIGN KEY(task, node) REFERENCES goal_nodes(task, id) ON DELETE CASCADE,
        CHECK (CASE kind
            WHEN 'check' THEN tool IS NOT NULL AND command IS NOT NULL AND seconds IS NOT NULL AND seconds > 0
            WHEN 'measure' THEN pattern IS NOT NULL AND percent IS NOT NULL AND percent BETWEEN 1 AND 100
            ELSE TRUE END)
    );

    -- What the harness saw of tool calls. `by_harness` is a check that it ran itself, and `changes` the number of the task when it
    -- began. `part_hash` and the lines say which part of a file, with which checksum, a call showed. `hash` is only there once the
    -- session has seen all of it.
    CREATE TABLE goal_calls(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        by TEXT NOT NULL CHECK (octet_length(by) BETWEEN 1 AND 200), node BIGINT, session TEXT NOT NULL, tool TEXT NOT NULL,
        input TEXT NOT NULL, output TEXT NOT NULL, error BOOLEAN NOT NULL DEFAULT FALSE, ran BOOLEAN NOT NULL DEFAULT FALSE,
        inner_call BOOLEAN NOT NULL DEFAULT FALSE, by_harness BOOLEAN NOT NULL DEFAULT FALSE,
        from_others BOOLEAN NOT NULL DEFAULT FALSE, folders TEXT[] NOT NULL DEFAULT '{}', path TEXT, hash TEXT,
        changes BIGINT, part_hash TEXT, from_line BIGINT, to_line BIGINT, to_end BOOLEAN,
        at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(), UNIQUE(task, by), UNIQUE(task, id),
        FOREIGN KEY(task, node) REFERENCES goal_nodes(task, id) ON DELETE CASCADE
    );
    CREATE INDEX goal_calls_by_task ON goal_calls(task, session, id);
    -- The calls that a fact rests on.
    CREATE TABLE goal_evidence(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, node BIGINT NOT NULL, call BIGINT NOT NULL,
        PRIMARY KEY(task, node, call),
        FOREIGN KEY(task, node) REFERENCES goal_nodes(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, call) REFERENCES goal_calls(task, id) ON DELETE CASCADE
    );
    -- `changes` is the number of the task when the look began, and `done` the same without those by checks. `who` looked.
    CREATE TABLE goal_results(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        by TEXT NOT NULL CHECK (octet_length(by) BETWEEN 1 AND 200), proof BIGINT NOT NULL, call BIGINT,
        who TEXT NOT NULL DEFAULT 'harness' CHECK (who IN ('harness', 'judge', 'user', 'fact')),
        passed BOOLEAN NOT NULL, said TEXT NOT NULL DEFAULT '', changes BIGINT, done BIGINT,
        from_others BOOLEAN NOT NULL DEFAULT FALSE, folders TEXT[] NOT NULL DEFAULT '{}',
        at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(), UNIQUE(task, by),
        FOREIGN KEY(task, proof) REFERENCES goal_proofs(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, call) REFERENCES goal_calls(task, id) ON DELETE CASCADE
    );
    CREATE INDEX goal_results_by_proof ON goal_results(task, proof, id);

    -- The map of what a goal is about: only where something is, and the checksum of the version that a node looked at.
    CREATE TABLE goal_things(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        what TEXT NOT NULL CHECK (length(what) BETWEEN 1 AND 30 AND what !~ '[[:cntrl:]]'),
        name TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 2000 AND name !~ '[[:cntrl:]]'),
        UNIQUE(task, what, name), UNIQUE(task, id)
    );
    CREATE TABLE goal_about(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, node BIGINT NOT NULL, thing BIGINT NOT NULL,
        hash TEXT CHECK (hash ~ '^[0-9a-f]{64}$'), call BIGINT, PRIMARY KEY(task, node, thing),
        FOREIGN KEY(task, node) REFERENCES goal_nodes(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, thing) REFERENCES goal_things(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, call) REFERENCES goal_calls(task, id) ON DELETE CASCADE
    );

    -- The checksum of each file below the paths in `frozen` of the task.
    CREATE TABLE goal_frozen(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, root TEXT NOT NULL, path TEXT NOT NULL, hash TEXT NOT NULL
    );
    -- A path can be longer than an index takes.
    CREATE INDEX goal_frozen_by_task ON goal_frozen(task);
    -- What nobody may change. `path` is from the project folder if it lies in there, and `looked` says that its files are in the next table.
    CREATE TABLE goal_limits(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        by TEXT NOT NULL CHECK (octet_length(by) BETWEEN 1 AND 200), words TEXT NOT NULL, rule TEXT NOT NULL,
        state TEXT NOT NULL CHECK (state IN ('suggested', 'on', 'dropped')), path TEXT NOT NULL DEFAULT '',
        from_others BOOLEAN NOT NULL DEFAULT FALSE, folders TEXT[] NOT NULL DEFAULT '{}', looked BOOLEAN NOT NULL DEFAULT FALSE,
        UNIQUE(task, by), UNIQUE(task, id)
    );
    -- The files below a limit as they were when someone last looked, since a command could change them all the same.
    CREATE TABLE goal_limit_files(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, of BIGINT NOT NULL, path TEXT NOT NULL, hash TEXT NOT NULL,
        FOREIGN KEY(task, of) REFERENCES goal_limits(task, id) ON DELETE CASCADE
    );
    CREATE INDEX goal_limit_files_of ON goal_limit_files(of);

    -- `id` is of the last claim, `holder` the worker while they have the item, and `ended` how they left it. The session and
    -- the tries stay for whoever takes the item over.
    CREATE TABLE goal_claims(
        item BIGINT PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, id TEXT NOT NULL UNIQUE,
        holder TEXT UNIQUE, until TIMESTAMPTZ, tries BIGINT NOT NULL DEFAULT 0, session TEXT, ended TEXT,
        FOREIGN KEY(task, item) REFERENCES goal_nodes(task, id) ON DELETE CASCADE
    );
    CREATE INDEX goal_claims_held ON goal_claims(task) WHERE holder IS NOT NULL;

    CREATE TABLE goal_events(
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        who TEXT NOT NULL, what TEXT NOT NULL, node BIGINT, words TEXT NOT NULL DEFAULT '',
        at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
    );
    CREATE INDEX goal_events_by_task ON goal_events(task, id);
    -- What each program that asks models for a task took of its budget, as whole sums that only it writes. The task has the sum of all.
    -- `held` is the most that its requests may take which are under way, and `foreseen` what is counted for them if nobody hears of it any more
    -- after `until`.
    CREATE TABLE goal_meters(
        id TEXT PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE,
        rounds BIGINT NOT NULL DEFAULT 0 CHECK (rounds >= 0), tokens BIGINT NOT NULL DEFAULT 0 CHECK (tokens >= 0),
        ms BIGINT NOT NULL DEFAULT 0 CHECK (ms >= 0), foreseen BIGINT NOT NULL DEFAULT 0 CHECK (foreseen >= 0),
        held BIGINT NOT NULL DEFAULT 0 CHECK (held >= foreseen), until TIMESTAMPTZ NOT NULL
    );
    CREATE INDEX goal_meters_by_task ON goal_meters(task);
    -- Which steps were saved. One whose answer got lost is tried again, and must not undo what others did since.
    CREATE TABLE goal_steps(
        id TEXT PRIMARY KEY, task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE
    );
    CREATE INDEX goal_steps_by_task ON goal_steps(task);
    -- How far the planner has read.
    CREATE TABLE goal_seen(task BIGINT PRIMARY KEY REFERENCES goal_tasks ON DELETE CASCADE, event BIGINT NOT NULL);
    CREATE TABLE goal_workers(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, name TEXT NOT NULL CHECK (octet_length(name) BETWEEN 1 AND 200),
        state TEXT NOT NULL CHECK (state IN ('works', 'idle', 'paused', 'stopped')), tokens BIGINT NOT NULL DEFAULT 0,
        PRIMARY KEY(task, name)
    );

    -- The graph of a task that has ended stays as it is, until the user goes on with the task. Locking the task here makes one
    -- that ends just now wait for this change, or the other way round. Of a task that is deleted, the row is gone already.
    CREATE FUNCTION goal_graph_stays() RETURNS trigger LANGUAGE plpgsql AS $$
    DECLARE
        those BIGINT[];
        one BIGINT;
        now TEXT;
    BEGIN
        IF TG_OP = 'TRUNCATE' THEN
            RAISE EXCEPTION 'Tasks are deleted one by one' USING ERRCODE = 'MG001';
        END IF;
        IF TG_OP = 'INSERT' THEN those := ARRAY[NEW.task];
        ELSIF TG_OP = 'DELETE' THEN those := ARRAY[OLD.task];
        ELSE those := ARRAY[OLD.task, NEW.task];
        END IF;
        FOREACH one IN ARRAY those LOOP
            SELECT state INTO now FROM goal_tasks WHERE id = one FOR NO KEY UPDATE;
            IF now IN ('done', 'blocked', 'needs_user', 'out_of_budget', 'stopped') THEN
                RAISE EXCEPTION 'Task % has ended (%), so its graph can not change', one, now USING ERRCODE = 'MG001';
            END IF;
        END LOOP;
        IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
        RETURN NEW;
    END $$;
    CREATE FUNCTION goal_task_stays() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN
        IF OLD.state IN ('done', 'blocked', 'needs_user', 'out_of_budget', 'stopped') AND NEW.state <> 'waiting' THEN
            RAISE EXCEPTION 'Task % has ended (%), so it can not change', OLD.id, OLD.state USING ERRCODE = 'MG001';
        END IF;
        RETURN NEW;
    END $$;
    CREATE TRIGGER goal_stays BEFORE UPDATE ON goal_tasks FOR EACH ROW EXECUTE FUNCTION goal_task_stays();
    -- The user sets a proof with a new task, so whoever changes one is somebody else.
    CREATE FUNCTION goal_proof_stays() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN
        RAISE EXCEPTION 'The proof of a goal never changes' USING ERRCODE = 'MG001';
    END $$;
    CREATE TRIGGER goal_proof_stays BEFORE UPDATE ON goal_proofs FOR EACH ROW EXECUTE FUNCTION goal_proof_stays();
    DO $$ DECLARE
        t TEXT;
        c TEXT;
    BEGIN
        FOREACH t IN ARRAY ARRAY['nodes', 'links', 'proofs', 'calls', 'evidence', 'results', 'things', 'about', 'frozen', 'limits',
                                 'limit_files', 'claims', 'events'] LOOP
            EXECUTE format('CREATE TRIGGER goal_stays BEFORE INSERT OR UPDATE OR DELETE ON goal_%s
                            FOR EACH ROW EXECUTE FUNCTION goal_graph_stays()', t);
            EXECUTE format('CREATE TRIGGER goal_stays_whole BEFORE TRUNCATE ON goal_%s
                            FOR EACH STATEMENT EXECUTE FUNCTION goal_graph_stays()', t);
        END LOOP;
        FOR t, c IN SELECT table_name, column_name FROM information_schema.columns WHERE table_schema = current_schema()
                    AND table_name LIKE 'goal\\_%' AND data_type IN ('text', 'ARRAY') LOOP
            EXECUTE format('ALTER TABLE %I ALTER %I SET STATISTICS 0', t, c);
        END LOOP;
    END $$;
", "
    -- In which round of the task a node was last changed. What is quiet for some rounds can be shortened in the overview.
    -- `stamp` grows with each change, also if somebody sets the clock back.
    CREATE SEQUENCE goal_stamps;
    ALTER TABLE goal_nodes ADD COLUMN round BIGINT NOT NULL DEFAULT 0, ADD COLUMN stamp BIGINT NOT NULL DEFAULT 0;
    CREATE INDEX goal_links_digests ON goal_links(task, to_id) WHERE what = 'digests';
    CREATE FUNCTION goal_node_round() RETURNS trigger LANGUAGE plpgsql AS $$
    BEGIN
        NEW.round := coalesce((SELECT rounds FROM goal_tasks WHERE id = NEW.task), 0);
        NEW.stamp := nextval('goal_stamps');
        RETURN NEW;
    END $$;
    CREATE TRIGGER goal_round BEFORE INSERT OR UPDATE ON goal_nodes FOR EACH ROW EXECUTE FUNCTION goal_node_round();
    -- The folders that a session had to do with, also by what its tools for the task gave it. Its later calls can hold text from there.
    CREATE TABLE goal_heard(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, session TEXT NOT NULL, folder TEXT NOT NULL
    );
    CREATE INDEX goal_heard_by_task ON goal_heard(task);
    ALTER TABLE goal_heard ALTER session SET STATISTICS 0;
    ALTER TABLE goal_heard ALTER folder SET STATISTICS 0;
", "
    -- What of the map nobody may go to yet, since it lies outside of what the user allowed. It waits there for them.
    ALTER TABLE goal_things ADD COLUMN outside BOOLEAN NOT NULL DEFAULT FALSE;
    -- From a thing to the one that it belongs to, or that led to it.
    CREATE TABLE goal_ties(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, thing BIGINT NOT NULL,
        what TEXT NOT NULL CHECK (what IN ('part_of', 'found_by')), other BIGINT NOT NULL,
        PRIMARY KEY(task, thing, what, other), CHECK (thing <> other),
        FOREIGN KEY(task, thing) REFERENCES goal_things(task, id) ON DELETE CASCADE,
        FOREIGN KEY(task, other) REFERENCES goal_things(task, id) ON DELETE CASCADE
    );
    CREATE INDEX goal_ties_other ON goal_ties(task, other);
    ALTER TABLE goal_ties ALTER what SET STATISTICS 0;
    CREATE TRIGGER goal_stays BEFORE INSERT OR UPDATE OR DELETE ON goal_ties FOR EACH ROW EXECUTE FUNCTION goal_graph_stays();
    CREATE TRIGGER goal_stays_whole BEFORE TRUNCATE ON goal_ties FOR EACH STATEMENT EXECUTE FUNCTION goal_graph_stays();
", "
    -- What a fact rests on beside its calls, such as a recorded request that another plugin keeps. Here is only what it was then.
    CREATE TABLE goal_brought(
        task BIGINT NOT NULL REFERENCES goal_tasks ON DELETE CASCADE, node BIGINT NOT NULL,
        what TEXT NOT NULL, id TEXT NOT NULL, sha256 TEXT NOT NULL, line TEXT NOT NULL,
        PRIMARY KEY(task, node, what, id), FOREIGN KEY(task, node) REFERENCES goal_nodes(task, id) ON DELETE CASCADE
    );
    ALTER TABLE goal_brought ALTER what SET STATISTICS 0, ALTER id SET STATISTICS 0, ALTER sha256 SET STATISTICS 0,
        ALTER line SET STATISTICS 0;
    CREATE TRIGGER goal_stays BEFORE INSERT OR UPDATE OR DELETE ON goal_brought FOR EACH ROW EXECUTE FUNCTION goal_graph_stays();
    CREATE TRIGGER goal_stays_whole BEFORE TRUNCATE ON goal_brought FOR EACH STATEMENT EXECUTE FUNCTION goal_graph_stays();
    -- The user wants one agent that plans and works, and no crew.
    ALTER TABLE goal_tasks ADD COLUMN alone BOOLEAN NOT NULL DEFAULT FALSE;
", "
    -- Where the workers of a goal work, if they could have containers: on the computer itself, or in some with a network.
    ALTER TABLE goal_tasks ADD COLUMN outside BOOLEAN NOT NULL DEFAULT FALSE, ADD COLUMN network BOOLEAN NOT NULL DEFAULT FALSE;
", "
    -- How long a call ran until it was saved, in milliseconds, so that what happened meanwhile is known. Nothing if nobody saw it begin.
    ALTER TABLE goal_calls ADD COLUMN took BIGINT;
", "
    -- A task that shares its map with no other goal of the project.
    ALTER TABLE goal_tasks ADD COLUMN apart BOOLEAN NOT NULL DEFAULT FALSE;
", "
    -- An item can come after others that have to be done first, and after facts that it follows from.
    ALTER TABLE goal_links DROP CONSTRAINT goal_links_what_check,
        ADD CONSTRAINT goal_links_what_check CHECK (what IN ('part_of', 'supports', 'about', 'replaces', 'digests', 'after'));
", "
    -- The model that judged. Nothing for what the harness or the user found, and for what is from before this.
    ALTER TABLE goal_results ADD COLUMN model TEXT;
    ALTER TABLE goal_events ADD COLUMN model TEXT;
    ALTER TABLE goal_results ALTER model SET STATISTICS 0;
    ALTER TABLE goal_events ALTER model SET STATISTICS 0;
", "
    -- The planner can judge that a goal is reached, by a fact that it names.
    ALTER TABLE goal_results DROP CONSTRAINT goal_results_who_check,
        ADD CONSTRAINT goal_results_who_check CHECK (who IN ('harness', 'judge', 'user', 'fact', 'planner')),
        ADD COLUMN fact BIGINT, ADD CONSTRAINT goal_results_by_fact CHECK ((who = 'planner') = (fact IS NOT NULL)),
        ADD FOREIGN KEY(task, fact) REFERENCES goal_nodes(task, id) ON DELETE CASCADE;
    -- The number of changes of the task, without those by checks, when a call was saved. So it is known what a fact is older than.
    ALTER TABLE goal_calls ADD COLUMN done BIGINT;
", "
    -- What a thing of the map works with, such as the operation of a service that a function calls.
    ALTER TABLE goal_ties DROP CONSTRAINT goal_ties_what_check,
        ADD CONSTRAINT goal_ties_what_check CHECK (what IN ('part_of', 'found_by', 'uses'));
"];
