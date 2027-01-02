-- SPDX-License-Identifier: Apache-2.0
-- The number of the last turn of a session. A turn takes the next number with
-- the lock on its session, so turns at the same time cannot take the same one.
-- NULL in a session from before this column: its turns say how far it is.
ALTER TABLE sessions ADD COLUMN last_ordinal INTEGER;
