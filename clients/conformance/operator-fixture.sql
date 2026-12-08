-- SPDX-License-Identifier: Apache-2.0
-- Historical rows for the disposable client conformance Server.
INSERT INTO console_actions
    (tenant_id, id, at, instance_id, auth_kind, subject, product, action, outcome)
VALUES
    ('ci-clients', '00000000-0000-4000-8000-000000000001', '2000-01-01T01:00:00Z', 'c01', 'proxy', 'c01-operator', 'server', 'token.issue', 'ok'),
    ('ci-clients', '00000000-0000-4000-8000-000000000002', '2000-01-01T02:00:00Z', 'c01', 'proxy', 'c01-operator', 'server', 'token.revoke', 'ok'),
    ('ci-clients', '00000000-0000-4000-8000-000000000003', '2000-01-01T03:00:00Z', 'c01', 'proxy', 'c01-different-operator', 'server', 'token.issue', 'ok'),
    ('ci-other',   '00000000-0000-4000-8000-000000000004', '2000-01-01T04:00:00Z', 'c01', 'proxy', 'c01-operator', 'server', 'token.issue', 'ok')
ON CONFLICT DO NOTHING;

INSERT INTO inference_attempts
    (tenant_id, attempt_id, purpose, stage, provider_config, model, caller,
     estimate_units, outcome, started_at, finished_at, latency_ms)
VALUES
    ('ci-clients', 'c01-attempt-own', 'probe', 'embedding', 'c01-private-endpoint', 'c01-fixture-model', 'c01', 1, 'succeeded', '2000-01-01T01:00:00Z', '2000-01-01T01:00:01Z', 17),
    ('ci-clients', 'c01-attempt-outside', 'probe', 'embedding', 'c01-private-endpoint', 'c01-fixture-model', 'c01', 1, 'succeeded', '2000-01-02T00:00:00Z', '2000-01-02T00:00:01Z', 1000),
    ('ci-other', 'c01-attempt-foreign', 'probe', 'embedding', 'c01-private-endpoint', 'c01-fixture-model', 'c01', 1, 'succeeded', '2000-01-01T02:00:00Z', '2000-01-01T02:00:01Z', 300)
ON CONFLICT DO NOTHING;
