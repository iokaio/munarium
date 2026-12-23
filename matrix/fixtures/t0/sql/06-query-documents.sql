-- SPDX-License-Identifier: Apache-2.0
-- Fictional append-only facts and account definitions for query-document tests.
-- The test adds and removes its own uniquely named rows with the fixture admin.
CREATE TABLE crm.query_document_accounts (
    account_id BIGINT PRIMARY KEY,
    region TEXT NOT NULL,
    effective_on DATE NOT NULL
);

CREATE TABLE crm.query_document_events (
    event_id BIGINT PRIMARY KEY,
    account_id BIGINT NOT NULL REFERENCES crm.query_document_accounts(account_id),
    effective_on DATE NOT NULL,
    amount BIGINT NOT NULL,
    private_note TEXT NOT NULL
);

GRANT SELECT ON crm.query_document_accounts TO matrix_reader;
GRANT SELECT (event_id, account_id, effective_on, amount)
    ON crm.query_document_events TO matrix_reader;
