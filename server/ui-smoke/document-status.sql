-- SPDX-License-Identifier: Apache-2.0
-- Historical test data for the reset-pass, acknowledgement and mapping reviews.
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

INSERT INTO matrix.mapping_runs
    (id, tenant_id, mapping_name, state, observations, ended_at)
VALUES
    ('harbour-shadow-run', 'harbour', 'pier-state', 'ok', 1, now());

INSERT INTO matrix.mapping_promotions
    (tenant_id, mapping_name, mapping_version, decision_id, actor, reason,
     identity_precision, value_conformance)
VALUES
    ('harbour', 'pier-state', 1, 'harbour-promotion', 'harbour-fixture',
     'The harbour register passed the shadow run.', 1, 1);
