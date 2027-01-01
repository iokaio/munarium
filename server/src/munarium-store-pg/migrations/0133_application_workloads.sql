-- SPDX-License-Identifier: Apache-2.0
-- A binding lets one exact issuer and subject act as one application. It
-- takes the place of an application key. No credential is stored here.
CREATE TABLE application_workloads (
    tenant_id TEXT NOT NULL,
    workload_id TEXT NOT NULL,
    application_id TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    stable_id TEXT NOT NULL,
    authorized_party TEXT,
    expires_at TIMESTAMPTZ NOT NULL,
    unbound_at TIMESTAMPTZ,
    last_used_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id, workload_id),
    FOREIGN KEY (tenant_id, application_id) REFERENCES application_registrations
);
CREATE UNIQUE INDEX application_workloads_live
    ON application_workloads (tenant_id, issuer, subject) WHERE unbound_at IS NULL;
CREATE INDEX application_workloads_application
    ON application_workloads (tenant_id, application_id);

-- One row per token that has issued a credential, shared by all replicas.
-- After expires_at no setting accepts the token any more.
CREATE TABLE application_workload_proofs (
    proof_digest TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    workload_id TEXT NOT NULL,
    uses INTEGER NOT NULL CHECK (uses > 0),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX application_workload_proofs_expiry ON application_workload_proofs (expires_at);
