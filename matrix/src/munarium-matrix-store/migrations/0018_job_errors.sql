-- SPDX-License-Identifier: Apache-2.0
-- Job errors (1.6.0): why a sync, document, query-document or mapping job
-- failed, in columns of its own. Before 1.6.0 the worker wrote the refusal
-- message into `run_id`, so a failed job named no run and its "run id" was
-- prose. Nullable, because a job that succeeded has no error.
ALTER TABLE matrix.sync_jobs ADD COLUMN error_code TEXT;
ALTER TABLE matrix.sync_jobs ADD COLUMN error_message TEXT;
ALTER TABLE matrix.mapping_jobs ADD COLUMN error_code TEXT;
ALTER TABLE matrix.mapping_jobs ADD COLUMN error_message TEXT;

-- Move the messages 1.5 stored as run ids to where they belong, so `run_id`
-- holds only run ids. A real run id is `srn-` or `mrn-` and 32 hex digits;
-- anything else on a failed job is a message. The code was never recorded,
-- so it stays empty for these rows.
UPDATE matrix.sync_jobs
   SET error_message = run_id, run_id = NULL
 WHERE state = 'failed' AND run_id IS NOT NULL
   AND run_id !~ '^srn-[0-9a-f]{32}$';
UPDATE matrix.mapping_jobs
   SET error_message = run_id, run_id = NULL
 WHERE state = 'failed' AND run_id IS NOT NULL
   AND run_id !~ '^mrn-[0-9a-f]{32}$';
