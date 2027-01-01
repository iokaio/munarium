-- SPDX-License-Identifier: Apache-2.0
-- Only verified mapping inputs are kept for proxy sessions. Direct sign-in
-- already has console_oidc_identities. No provider token is stored here.
ALTER TABLE console_sessions ADD COLUMN approval_inputs JSONB;

CREATE TABLE console_approvals (
    tenant_id TEXT NOT NULL,
    id UUID NOT NULL,
    request JSONB NOT NULL,
    digest TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    expires_at TIMESTAMPTZ NOT NULL,
    outcome TEXT NOT NULL DEFAULT 'pending' CHECK (outcome IN ('pending','approved','declined')),
    receipt JSONB,
    PRIMARY KEY (tenant_id, id),
    CHECK ((outcome = 'pending') = (receipt IS NULL))
);
CREATE INDEX console_approvals_recent ON console_approvals (tenant_id, created_at DESC, id DESC);

-- Export only the opaque correlation ID for the three approval events.
-- The export capture trigger already supplies the action and outcome.
CREATE FUNCTION audit_export_approval_id() RETURNS trigger LANGUAGE plpgsql
SET search_path FROM CURRENT AS $$
DECLARE
    approval TEXT;
BEGIN
    SELECT decision_id INTO approval FROM console_actions
      WHERE tenant_id = NEW.tenant_id AND id = NEW.row_key::uuid;
    IF approval IS NOT NULL THEN
        NEW.metadata := NEW.metadata || jsonb_build_object('approval_id', approval);
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_export_approval_id BEFORE INSERT ON audit_export_events
    FOR EACH ROW WHEN (NEW.source = 'console_actions' AND NEW.metadata->>'action'
        IN ('approval.file', 'approval.approve', 'approval.decline'))
    EXECUTE FUNCTION audit_export_approval_id();
