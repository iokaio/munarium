-- SPDX-License-Identifier: Apache-2.0
-- Historical test data for the reset-pass and acknowledgement reviews.
-- The capture run still uses the signed-in operator's Matrix grants.
INSERT INTO matrix.document_source_cursors
    (tenant_id, asset_ref, scope_id, enumeration_id, enumeration_epoch)
VALUES
    ('harbour', 'harbour-notices@1',
     'folder:5459956452494879eac311add61afd01c624fd4f6d449c2d01d4c821a521ca27',
     'harbour-enumeration', 1);

INSERT INTO matrix.document_source_denials
    (id, tenant_id, asset_ref, item_id, reason, mapped_class, server_path)
VALUES
    ('harbour-expired-notice', 'harbour', 'harbour-notices@1',
     'archived-notice.md', 'deleted', 'readers', 'uploads/harbour-notices/archived-notice.md');
