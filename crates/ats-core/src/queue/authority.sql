-- Apply in the independently administered provisioning database, outside the recovery
-- domain of the serving database. Serving logins and the serving migration identity are
-- never granted ownership or mutation access here.
CREATE SCHEMA queue_approval;
REVOKE ALL ON SCHEMA queue_approval FROM PUBLIC;

CREATE TABLE queue_approval.reader (
    login_name name PRIMARY KEY,
    installation_id uuid NOT NULL
);

CREATE TABLE queue_approval.approval (
    installation_id uuid NOT NULL,
    login_name name NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    PRIMARY KEY (installation_id, login_name)
);

-- The durable disposition is the only source of the served admission state. A pending or
-- withdrawn entry keeps admission closed across a failed local publication, and only an
-- explicit reconcile of the exact approved revision and digest can reopen it.
CREATE TABLE queue_approval.disposition (
    installation_id uuid NOT NULL,
    login_name name NOT NULL,
    state text NOT NULL CHECK (state IN ('pending', 'withdrawn', 'open')),
    revision bigint NOT NULL CHECK (revision > 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    changed_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (installation_id, login_name),
    FOREIGN KEY (installation_id, login_name)
        REFERENCES queue_approval.approval (installation_id, login_name)
);

-- The authority administrator is the only role that changes an approval or its disposition.
-- Withdrawal waits for every foreign reader of both rows before it closes admission.
CREATE FUNCTION queue_approval.withdraw(expected_installation uuid, login name)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    approved queue_approval.approval%ROWTYPE;
BEGIN
    SELECT * INTO STRICT approved FROM queue_approval.approval a
        WHERE a.installation_id = expected_installation AND a.login_name = withdraw.login
        FOR UPDATE;
    UPDATE queue_approval.disposition d
        SET state = 'withdrawn', changed_at = clock_timestamp()
        WHERE d.installation_id = expected_installation AND d.login_name = withdraw.login;
END
$$;

-- A new baseline is published closed: admission stays pending until reconcile sees the same
-- revision and digest that the serving installation publishes locally.
CREATE FUNCTION queue_approval.publish(expected_installation uuid, login name,
    new_revision bigint, new_digest bytea)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    approved queue_approval.approval%ROWTYPE;
BEGIN
    IF new_revision IS NULL OR new_revision <= 0
       OR new_digest IS NULL OR octet_length(new_digest) <> 32 THEN
        RAISE EXCEPTION 'invalid queue approval' USING ERRCODE = '22023';
    END IF;
    INSERT INTO queue_approval.approval (installation_id, login_name, revision, digest)
        VALUES (expected_installation, publish.login, 1, new_digest)
        ON CONFLICT DO NOTHING;
    IF FOUND THEN
        -- First publication of this login: the new approval is published pending.
        IF new_revision <> 1 THEN
            RAISE EXCEPTION 'the first queue approval revision must be 1' USING ERRCODE = '22023';
        END IF;
        INSERT INTO queue_approval.disposition (installation_id, login_name, state, revision, digest)
            VALUES (expected_installation, publish.login, 'pending', 1, new_digest);
        RETURN;
    END IF;
    SELECT * INTO STRICT approved FROM queue_approval.approval a
        WHERE a.installation_id = expected_installation AND a.login_name = publish.login
        FOR UPDATE;
    IF EXISTS (SELECT 1 FROM queue_approval.disposition d
        WHERE d.installation_id = expected_installation AND d.login_name = publish.login
        AND d.state = 'open') THEN
        RAISE EXCEPTION 'queue admission must be withdrawn before publication' USING ERRCODE = '42501';
    END IF;
    IF new_revision <= approved.revision THEN
        RAISE EXCEPTION 'queue approval revision must advance' USING ERRCODE = '22023';
    END IF;
    UPDATE queue_approval.approval a SET revision = new_revision, digest = new_digest
        WHERE a.installation_id = expected_installation AND a.login_name = publish.login;
    UPDATE queue_approval.disposition d SET state = 'pending', revision = new_revision,
        digest = new_digest, changed_at = clock_timestamp()
        WHERE d.installation_id = expected_installation AND d.login_name = publish.login;
END
$$;

-- Reopens only the exact approved revision and digest. The serving installation must then
-- verify the same values and its actual effective baseline before it reopens local admission,
-- so a mismatched local publication stays closed even when this authority entry is open.
CREATE FUNCTION queue_approval.reconcile(expected_installation uuid, login name,
    expected_revision bigint, expected_digest bytea)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    approved queue_approval.approval%ROWTYPE;
BEGIN
    SELECT * INTO STRICT approved FROM queue_approval.approval a
        WHERE a.installation_id = expected_installation AND a.login_name = reconcile.login
        FOR UPDATE;
    IF approved.revision IS DISTINCT FROM expected_revision
       OR approved.digest IS DISTINCT FROM expected_digest THEN
        RETURN false;
    END IF;
    UPDATE queue_approval.disposition d SET state = 'open', changed_at = clock_timestamp()
        WHERE d.installation_id = expected_installation AND d.login_name = reconcile.login
        AND d.revision = expected_revision AND d.digest = expected_digest;
    RETURN FOUND;
END
$$;

-- The foreign mapping is authenticated as a read-only, installation-specific login.
-- Access to the view cannot grant direct access to the approval records. Read locks on the
-- approval and disposition rows persist in the foreign transaction; the serving transaction
-- additionally holds its local provisioning fence. Withdrawal closes and drains that local
-- fence before modifying this authority.
CREATE FUNCTION queue_approval.read_current() RETURNS TABLE (installation_id uuid,
    login_name name, revision bigint, digest bytea, admission_open boolean)
LANGUAGE sql SECURITY DEFINER VOLATILE SET search_path = pg_catalog, pg_temp AS $$
    SELECT a.installation_id, a.login_name, a.revision, a.digest, d.state = 'open'
    FROM queue_approval.approval a
    JOIN queue_approval.disposition d
      ON d.installation_id = a.installation_id AND d.login_name = a.login_name
    JOIN queue_approval.reader r ON r.installation_id = a.installation_id
    WHERE r.login_name = session_user
    FOR SHARE OF a, d, r
$$;

CREATE VIEW queue_approval.current_approval AS SELECT * FROM queue_approval.read_current();

REVOKE ALL ON ALL TABLES IN SCHEMA queue_approval FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA queue_approval FROM PUBLIC;
