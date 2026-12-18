-- Organization OIDC configuration and one-time sign-in flows (ATS-001 S11a).
CREATE TABLE sso_oidc_configurations (
    organization_id uuid PRIMARY KEY REFERENCES organizations (id),
    issuer text NOT NULL CHECK (char_length(issuer) BETWEEN 1 AND 2048),
    client_id text NOT NULL CHECK (char_length(client_id) BETWEEN 1 AND 255),
    client_secret_ciphertext bytea NOT NULL CHECK (octet_length(client_secret_ciphertext) >= 33),
    allowed_email_domains text[] NOT NULL CHECK (cardinality(allowed_email_domains) BETWEEN 1 AND 20),
    enabled boolean NOT NULL,
    updated_at timestamptz NOT NULL,
    updated_by uuid NOT NULL,
    FOREIGN KEY (organization_id, updated_by) REFERENCES users (organization_id, id)
);

-- Only the domain-separated cookie hash is stored. State, nonce, and the PKCE verifier
-- are derived from the cookie each time and never written to the database.
CREATE TABLE sso_sign_in_flows (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    lookup_key bytea NOT NULL UNIQUE CHECK (octet_length(lookup_key) = 32),
    redirect text NOT NULL CHECK (char_length(redirect) BETWEEN 1 AND 2048),
    -- Digest of the issuer and client ID used to start the flow.
    provider_binding bytea NOT NULL CHECK (octet_length(provider_binding) = 32),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL CHECK (expires_at > created_at),
    used_at timestamptz
);

CREATE INDEX sso_sign_in_flows_expires_at_idx ON sso_sign_in_flows (expires_at);
CREATE INDEX sso_sign_in_flows_used_at_idx ON sso_sign_in_flows (used_at) WHERE used_at IS NOT NULL;

ALTER TABLE sso_oidc_configurations ENABLE ROW LEVEL SECURITY;
ALTER TABLE sso_oidc_configurations FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON sso_oidc_configurations
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));

ALTER TABLE sso_sign_in_flows ENABLE ROW LEVEL SECURITY;
ALTER TABLE sso_sign_in_flows FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON sso_sign_in_flows
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
