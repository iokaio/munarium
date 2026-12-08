-- SPDX-License-Identifier: Apache-2.0
-- 1.6.0 unit S-04 (console defect F3): a recorded turn keeps the permitted
-- collections it skipped and why, as [{"collection": <name>, "reason": <code>}].
-- An empty array means none were skipped. NULL marks a row written before this
-- migration, whose skipped list was never recorded; readers say so rather than
-- reporting "none skipped". Additive and nullable: existing rows are untouched.
ALTER TABLE session_turns ADD COLUMN IF NOT EXISTS skipped JSONB;
