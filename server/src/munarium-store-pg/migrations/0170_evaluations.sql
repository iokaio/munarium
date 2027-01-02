-- SPDX-License-Identifier: Apache-2.0
-- 0170: frozen evaluations that an operator starts in the console.
--
-- evaluation_keys holds the expected answers and nothing else holds them.
-- Only the module evaluations.rs of this crate reads or writes it, with the
-- role that Server itself uses. No search, prompt, report or export reads
-- it. Do not grant it to a reporting role. Its rows go with their run, and
-- an operator can delete them earlier and keep the scores.
--
-- Additive. An older Server reads none of these tables, and a run waits until
-- a Server that knows them takes its next question.
CREATE TABLE evaluation_runs (
    tenant_id text NOT NULL,
    id text NOT NULL,
    runbook_ref text NOT NULL,
    -- The caller, the limits and the frozen call count.
    plan jsonb NOT NULL,
    -- The kind of expectation of each question, without its content.
    outline jsonb NOT NULL,
    -- SHA-256 of the uploaded file, until the keys are deleted.
    file_hash text CHECK (file_hash ~ '^[0-9a-f]{64}$'),
    -- What decides about the rights of the person who started the run.
    starter jsonb NOT NULL,
    created_by text NOT NULL,
    parallel integer NOT NULL CHECK (parallel > 0),
    delete_keys boolean NOT NULL,
    keys_deleted_at timestamptz,
    -- 'ending' takes no new question and finishes after those under way.
    state text NOT NULL DEFAULT 'prepared'
        CHECK (state IN ('prepared','active','stopped','ending','finished')),
    stop text NOT NULL DEFAULT '',
    manifest jsonb,
    result jsonb,
    -- The oldest time is next. Taking a question moves the run to the end.
    next_at timestamptz NOT NULL DEFAULT now(),
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    finished_at timestamptz,
    PRIMARY KEY (tenant_id, id),
    CHECK ((state = 'finished') = (result IS NOT NULL))
);
CREATE INDEX evaluation_runs_next ON evaluation_runs (next_at) WHERE state IN ('active','ending');
CREATE INDEX evaluation_runs_list ON evaluation_runs (tenant_id, created_at DESC, id DESC);

CREATE TABLE evaluation_questions (
    tenant_id text NOT NULL,
    run_id text NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal >= 0),
    question_id text NOT NULL,
    ask text NOT NULL,
    split text NOT NULL,
    -- 'asked' is committed before the turn is sent. Such a question is never
    -- asked again, because a model call may have happened.
    state text NOT NULL DEFAULT 'waiting'
        CHECK (state IN ('waiting','taken','asked','done')),
    session_id text,
    holder uuid,
    lease_until timestamptz,
    PRIMARY KEY (tenant_id, run_id, ordinal),
    FOREIGN KEY (tenant_id, run_id) REFERENCES evaluation_runs ON DELETE CASCADE,
    CHECK ((state IN ('taken','asked')) = (holder IS NOT NULL)),
    CHECK ((holder IS NULL) = (lease_until IS NULL))
) WITH (fillfactor = 80);
CREATE INDEX evaluation_questions_open ON evaluation_questions (tenant_id, run_id, ordinal)
    WHERE state <> 'done';
CREATE INDEX evaluation_questions_lease ON evaluation_questions (lease_until)
    WHERE lease_until IS NOT NULL;

CREATE TABLE evaluation_keys (
    tenant_id text NOT NULL,
    run_id text NOT NULL,
    ordinal integer NOT NULL,
    expectation jsonb NOT NULL,
    PRIMARY KEY (tenant_id, run_id, ordinal),
    FOREIGN KEY (tenant_id, run_id, ordinal) REFERENCES evaluation_questions ON DELETE CASCADE
);

-- No answer text: it stays in the session, where its access and retention
-- rules apply. evidence has the names of the served sources.
CREATE TABLE evaluation_outcomes (
    tenant_id text NOT NULL,
    run_id text NOT NULL,
    ordinal integer NOT NULL,
    outcome jsonb NOT NULL,
    evidence jsonb NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, run_id, ordinal),
    FOREIGN KEY (tenant_id, run_id, ordinal) REFERENCES evaluation_questions ON DELETE CASCADE
);

-- An outcome is written once. It is deleted only with its run.
CREATE FUNCTION evaluation_outcome_fixed() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION 'an evaluation outcome cannot change' USING ERRCODE = '23514';
END;
$$;
CREATE TRIGGER evaluation_outcome_fixed BEFORE UPDATE ON evaluation_outcomes
    FOR EACH ROW EXECUTE FUNCTION evaluation_outcome_fixed();
