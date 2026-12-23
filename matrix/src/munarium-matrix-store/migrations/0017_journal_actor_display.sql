-- SPDX-License-Identifier: Apache-2.0
-- Operator identity (1.6.0): the display name of the operator a journal row
-- was written for. `actor` holds the verified issuer and subject; this column
-- holds the human-readable claim beside it. Nullable, because a static-token
-- caller and every row written before 1.6.0 have no display name.
ALTER TABLE matrix.journal ADD COLUMN actor_display TEXT;
