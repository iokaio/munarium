-- SPDX-License-Identifier: Apache-2.0
-- Add the next fictional event after capturing the first slice.
INSERT INTO crm.query_document_events (event_id, account_id, effective_on, amount, private_note)
VALUES (2, 1, '2026-10-31', 20, 'hidden-fixture');
