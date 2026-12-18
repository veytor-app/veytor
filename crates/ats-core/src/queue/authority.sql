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
    admission_open boolean NOT NULL DEFAULT false,
    PRIMARY KEY (installation_id, login_name)
);

-- The foreign mapping is authenticated as a read-only, installation-specific login.
-- Access to the view cannot grant direct access to the approval records. Read locks persist
-- in the foreign transaction; the serving transaction additionally holds its local provisioning
-- fence. Withdrawal closes and drains that local fence before modifying this authority.
CREATE FUNCTION queue_approval.read_current() RETURNS SETOF queue_approval.approval
LANGUAGE sql SECURITY DEFINER VOLATILE SET search_path = pg_catalog AS $$
    SELECT a.* FROM queue_approval.approval a
    JOIN queue_approval.reader r ON r.installation_id = a.installation_id
    WHERE r.login_name = session_user
    FOR SHARE OF a, r
$$;

CREATE VIEW queue_approval.current_approval AS SELECT * FROM queue_approval.read_current();
REVOKE ALL ON ALL TABLES IN SCHEMA queue_approval FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA queue_approval FROM PUBLIC;
