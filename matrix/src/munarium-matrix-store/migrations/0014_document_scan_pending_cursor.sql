-- SPDX-License-Identifier: Apache-2.0

-- A folder traversal may be resumed without changing its last completed
-- checkpoint. The pending position is discarded when a pass is reset.
ALTER TABLE matrix.document_source_cursors ADD COLUMN pending_cursor TEXT;
