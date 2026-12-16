-- API keys (docs/specs/multi-tenant-workspaces.md §5.5, §7.7; ADR 0003 §1, §4; ADR 0007 §1).
--
-- A key is `tlv_<key_id>_<secret>`. `key_id` is public (16 lowercase base32 characters) and
-- `display_prefix` is `tlv_<key_id>`, which identifies a key and cannot authenticate. The secret
-- is never stored: `secret_hash` holds the SHA-256 of its 32 random bytes.
--
-- The API creates only the grants of §5.5: organization-wide `admin` (no business unit), or
-- `recruiter`, `hiring_manager`, or `interviewer` in one business unit of the key's own
-- organization. The table also holds a grant the API never creates (a `client_reviewer` grant, or
-- a role paired with the wrong kind of unit, written by another build or by hand): such a row is
-- listed so an administrator can revoke it, and it never authenticates (spec §11 S8a item 10).
--
-- Row-level security is enabled and forced with the `tenant_isolation` policy. Composite foreign
-- keys keep a key's creator and unit in the key's own organization.

CREATE TABLE api_keys (
    id uuid PRIMARY KEY,
    organization_id uuid NOT NULL REFERENCES organizations (id),
    key_id text NOT NULL UNIQUE CHECK (key_id ~ '^[a-z2-7]{16}$'),
    display_prefix text NOT NULL GENERATED ALWAYS AS ('tlv_' || key_id) STORED,
    secret_hash bytea NOT NULL CHECK (octet_length(secret_hash) = 32),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80),
    grant_role text NOT NULL
        CHECK (grant_role IN ('admin', 'recruiter', 'hiring_manager', 'interviewer', 'client_reviewer')),
    business_unit_id uuid,
    created_by uuid NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz,
    expires_at timestamptz,
    revoked_at timestamptz,
    CHECK (expires_at IS NULL OR expires_at > created_at),
    UNIQUE (organization_id, id),
    FOREIGN KEY (organization_id, created_by) REFERENCES users (organization_id, id),
    FOREIGN KEY (organization_id, business_unit_id) REFERENCES business_units (organization_id, id)
);

-- A name is unique per organization among keys that are not revoked (spec §5.5).
CREATE UNIQUE INDEX api_keys_active_name_idx
    ON api_keys (organization_id, name) WHERE revoked_at IS NULL;

CREATE INDEX api_keys_organization_created_idx ON api_keys (organization_id, created_at DESC);

ALTER TABLE api_keys ENABLE ROW LEVEL SECURITY;
ALTER TABLE api_keys FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON api_keys
    USING (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()))
    WITH CHECK (organization_id = (SELECT talvoro_current_organization()) OR (SELECT talvoro_system_access()));
