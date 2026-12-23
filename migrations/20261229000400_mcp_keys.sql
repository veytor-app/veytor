-- MCP keys (docs/specs/mcp-server-and-webhooks.md §5.1; ADR 0020 B1).
--
-- An MCP key is a row of `api_keys` with the same format, secret hash, and `key_id` namespace as
-- an organization key. It has no grant: it acts as its user, only on `/mcp`, and expires within
-- 90 days. Every existing row is an organization key.

ALTER TABLE api_keys
    ADD COLUMN kind text NOT NULL DEFAULT 'organization'
        CONSTRAINT api_keys_kind_check CHECK (kind IN ('organization', 'mcp')),
    ADD COLUMN scopes text[] NOT NULL DEFAULT '{}',
    ADD COLUMN user_id uuid,
    ADD CONSTRAINT api_keys_user_fkey
        FOREIGN KEY (organization_id, user_id) REFERENCES users (organization_id, id),
    ALTER COLUMN grant_role DROP NOT NULL,
    ADD CONSTRAINT api_keys_kind_shape_check CHECK (
        (kind = 'organization' AND scopes = '{}' AND grant_role IS NOT NULL AND user_id IS NULL)
        OR (
            kind = 'mcp'
            AND scopes = '{mcp:invoke}'
            AND grant_role IS NULL
            AND business_unit_id IS NULL
            -- Explicit: a NULL would make the equality unknown, which a CHECK accepts.
            AND user_id IS NOT NULL
            AND user_id = created_by
            AND expires_at IS NOT NULL
            AND expires_at <= created_at + interval '2160 hours'
        )
    );

-- Only organization key names are unique.
DROP INDEX api_keys_active_name_idx;
CREATE UNIQUE INDEX api_keys_active_name_idx
    ON api_keys (organization_id, name) WHERE revoked_at IS NULL AND kind = 'organization';

CREATE INDEX api_keys_mcp_user_idx
    ON api_keys (user_id) WHERE kind = 'mcp' AND revoked_at IS NULL;
