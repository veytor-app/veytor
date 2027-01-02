-- Installed only by the protected-layout migration identity, in one transaction.
-- The independent approval reader is provisioned separately before serving is enabled.
CREATE SCHEMA queue_runtime;
REVOKE ALL ON SCHEMA queue_runtime FROM PUBLIC;

CREATE TABLE queue_runtime.installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    installation_id uuid NOT NULL,
    cutover_revision bigint NOT NULL,
    complete boolean NOT NULL DEFAULT false
);

CREATE TABLE queue_runtime.local_approval (
    login_name name PRIMARY KEY,
    -- Revision 0 with an all-zero digest is an enrolled login that has no published baseline yet.
    revision bigint NOT NULL CHECK (revision >= 0),
    digest bytea NOT NULL CHECK (octet_length(digest) = 32),
    admission_open boolean NOT NULL DEFAULT false CHECK (NOT admission_open OR revision > 0)
);

-- Enrolls a serving login with closed admission and no published baseline. Publication then
-- starts at revision 1, in step with the first approval in the independent authority.
CREATE FUNCTION queue_runtime.enroll_login(expected_installation uuid, login name)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed uuid;
BEGIN
    SELECT i.installation_id INTO STRICT installed FROM queue_runtime.installation i
        WHERE i.singleton FOR UPDATE;
    IF installed IS DISTINCT FROM expected_installation THEN
        RAISE EXCEPTION 'queue installation does not match' USING ERRCODE = '42501';
    END IF;
    INSERT INTO queue_runtime.local_approval (login_name, revision, digest, admission_open)
        VALUES (login, 0, '\x0000000000000000000000000000000000000000000000000000000000000000', false);
END
$$;
REVOKE ALL ON FUNCTION queue_runtime.enroll_login(uuid, name) FROM PUBLIC;

-- The installation administrator closes local admission and commits before the
-- independent authority can withdraw its approval. The exclusive provisioning fence
-- waits for every operation that read the prior approval, so a committed closure has
-- drained them. A failed or rolled-back transaction never establishes a closure.
CREATE FUNCTION queue_runtime.close_admission(expected_installation uuid, login name)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed uuid;
BEGIN
    SELECT i.installation_id INTO STRICT installed FROM queue_runtime.installation i
        WHERE i.singleton FOR UPDATE;
    IF installed IS DISTINCT FROM expected_installation THEN
        RAISE EXCEPTION 'queue installation does not match' USING ERRCODE = '42501';
    END IF;
    UPDATE queue_runtime.local_approval a SET admission_open = false WHERE a.login_name = login;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'queue provisioning login is not installed' USING ERRCODE = '42501';
    END IF;
END
$$;
REVOKE ALL ON FUNCTION queue_runtime.close_admission(uuid, name) FROM PUBLIC;

-- Publishes the locally verified baseline while admission is closed. The exclusive fence
-- serializes with every prior reader, and the digest must describe the actual grants and
-- bindings of the login being published. This never opens admission.
CREATE FUNCTION queue_runtime.publish_admission(expected_installation uuid, login name,
    new_revision bigint, new_digest bytea)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed uuid;
    approved queue_runtime.local_approval%ROWTYPE;
    actual bytea;
    baseline jsonb;
BEGIN
    SELECT i.installation_id INTO STRICT installed FROM queue_runtime.installation i
        WHERE i.singleton FOR UPDATE;
    IF installed IS DISTINCT FROM expected_installation THEN
        RAISE EXCEPTION 'queue installation does not match' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO STRICT approved FROM queue_runtime.local_approval a
        WHERE a.login_name = publish_admission.login FOR UPDATE;
    IF approved.admission_open THEN
        RAISE EXCEPTION 'queue admission must be closed before publication' USING ERRCODE = '42501';
    END IF;
    IF new_revision IS NULL OR new_revision <= approved.revision
       OR new_digest IS NULL OR octet_length(new_digest) <> 32 THEN
        RAISE EXCEPTION 'invalid queue approval' USING ERRCODE = '22023';
    END IF;
    baseline := queue_runtime.effective_baseline(publish_admission.login);
    actual := sha256(convert_to(baseline::text, 'UTF8'));
    IF actual IS DISTINCT FROM new_digest
       OR baseline -> 'routines' IS DISTINCT FROM queue_runtime.expected_routines(publish_admission.login)
       OR queue_runtime.has_queue_relation_access(publish_admission.login) THEN
        RAISE EXCEPTION 'queue provisioning baseline does not match' USING ERRCODE = '42501';
    END IF;
    UPDATE queue_runtime.local_approval a SET revision = new_revision, digest = new_digest
        WHERE a.login_name = publish_admission.login;
END
$$;
REVOKE ALL ON FUNCTION queue_runtime.publish_admission(uuid, name, bigint, bytea) FROM PUBLIC;

-- Reopens local admission only when the independent authority is open at the exact local
-- revision and digest, and the actual effective baseline still agrees with both. A local
-- approval mismatch or an unreachable or withdrawn authority stays closed.
CREATE FUNCTION queue_runtime.reopen_admission(expected_installation uuid, login name)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
    approved queue_runtime.local_approval%ROWTYPE;
    independent record;
    actual bytea;
    baseline jsonb;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'queue operations require read committed transactions' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO STRICT installed FROM queue_runtime.installation i
        WHERE i.singleton FOR UPDATE;
    IF installed.installation_id IS DISTINCT FROM expected_installation
       OR installed.cutover_revision <> 1 OR NOT installed.complete THEN
        RAISE EXCEPTION 'queue cutover is incomplete or incorrect' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO STRICT approved FROM queue_runtime.local_approval a
        WHERE a.login_name = reopen_admission.login FOR UPDATE;
    IF approved.admission_open THEN
        RAISE EXCEPTION 'queue admission is already open' USING ERRCODE = '42501';
    END IF;
    IF NOT queue_runtime.valid_authority_source(reopen_admission.login) THEN
        RAISE EXCEPTION 'queue authority is not an authenticated foreign source' USING ERRCODE = '42501';
    END IF;
    SELECT a.revision, a.digest, a.admission_open INTO STRICT independent
        FROM queue_runtime.current_approval a
        WHERE a.installation_id = installed.installation_id AND a.login_name = reopen_admission.login;
    baseline := queue_runtime.effective_baseline(reopen_admission.login);
    actual := sha256(convert_to(baseline::text, 'UTF8'));
    IF independent.admission_open IS DISTINCT FROM true
       OR independent.revision IS DISTINCT FROM approved.revision
       OR independent.digest IS DISTINCT FROM approved.digest
       OR actual IS DISTINCT FROM approved.digest
       OR baseline -> 'routines' IS DISTINCT FROM queue_runtime.expected_routines(reopen_admission.login)
       OR queue_runtime.has_queue_relation_access(reopen_admission.login) THEN
        RAISE EXCEPTION 'queue provisioning is not currently approved' USING ERRCODE = '42501';
    END IF;
    UPDATE queue_runtime.local_approval a SET admission_open = true WHERE a.login_name = reopen_admission.login;
END
$$;
REVOKE ALL ON FUNCTION queue_runtime.reopen_admission(uuid, name) FROM PUBLIC;

CREATE TABLE queue_runtime.binding (
    login_name name NOT NULL REFERENCES queue_runtime.local_approval(login_name),
    queue_name text NOT NULL CHECK (queue_name IN (
        'system.noop', 'llm.purge_rate_windows', 'privacy.delete_objects',
        'privacy.sweep_organization', 'privacy.retention_sweep', 'privacy.recover_key_notices',
        'privacy.deliver_notice', 'storage.delete_due_objects', 'storage.enqueue_due_deletions',
        'pipeline.stage_entry', 'messaging.deliver', 'screening.turn', 'screening.expire_sweep',
        'webhooks.dispatch', 'webhooks.recovery', 'webhooks.retention'
    )),
    operation text NOT NULL CHECK (operation IN (
        'register', 'enqueue', 'schedule', 'claim', 'reclaim', 'renew',
        'complete', 'fail', 'defer', 'recovery'
    )),
    scope text NOT NULL CHECK (scope IN ('global', 'fleet', 'organization')),
    organization_id uuid,
    CHECK ((scope = 'organization') = (organization_id IS NOT NULL)),
    UNIQUE NULLS NOT DISTINCT (login_name, queue_name, operation, scope, organization_id)
);

-- Canonical digest input. Independently approved grants and bindings are compared with the
-- current effective grants, including access reachable through inherited or assumable roles.
CREATE FUNCTION queue_runtime.effective_baseline(login name) RETURNS jsonb
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT jsonb_build_object(
        'routines', COALESCE((
            SELECT jsonb_agg(signature ORDER BY signature)
            FROM (
                SELECT format('%I.%I(%s)', n.nspname, p.proname,
                              oidvectortypes(p.proargtypes)) AS signature
                FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
                WHERE n.nspname = 'queue_runtime'
                AND EXISTS (
                    SELECT 1 FROM pg_catalog.pg_roles r
                    WHERE pg_has_role(login, r.oid, 'MEMBER')
                    AND has_function_privilege(r.oid, p.oid, 'EXECUTE')
                )
            ) AS signatures
        ), '[]'::jsonb),
        'bindings', COALESCE((
            SELECT jsonb_agg(jsonb_build_object(
                'queue', b.queue_name, 'operation', b.operation, 'scope', b.scope,
                'organization_id', b.organization_id
            ) ORDER BY b.queue_name, b.operation, b.scope, b.organization_id)
            FROM queue_runtime.binding b WHERE b.login_name = login
        ), '[]'::jsonb)
    )
$$;

-- Fixed signatures the installer may grant for each operation. A baseline cannot authorize
-- execution of internal verifier, signing-key, or lease mutation helpers.
CREATE FUNCTION queue_runtime.expected_routines(login name) RETURNS jsonb
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH inventory(operation, signature) AS (VALUES
        ('register', 'queue_runtime.register(text)'),
        ('claim', 'queue_runtime.claim(text, uuid)'),
        ('reclaim', 'queue_runtime.reclaim(text, uuid)'),
        ('renew', 'queue_runtime.renew(text, uuid, uuid, integer, uuid)'),
        ('complete', 'queue_runtime.complete(text, uuid, uuid, integer, uuid)'),
        ('fail', 'queue_runtime.fail(text, uuid, uuid, integer, uuid)'),
        ('defer', 'queue_runtime.defer(text, uuid, uuid, integer, uuid)')
    ), signatures(signature) AS (
        SELECT 'queue_runtime.ready(uuid)'
        UNION SELECT i.signature FROM inventory i JOIN queue_runtime.binding b ON b.operation = i.operation
            WHERE b.login_name = login
        UNION SELECT 'queue_runtime.stage_entry_recovery_eligible(uuid, uuid)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'recovery'
        UNION SELECT 'queue_runtime.enqueue_stage_entry(uuid, uuid)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.authorize_stage_entry(uuid, uuid, text, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.enqueue_webhook_dispatch(uuid, uuid, interval)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'webhooks.dispatch' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.authorize_webhook_dispatch(uuid, uuid, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'webhooks.dispatch' AND b.operation = 'enqueue'
    ) SELECT jsonb_agg(signature ORDER BY signature) FROM signatures
$$;

-- Queue relations and their dependent projections must be inaccessible even through a role
-- that can be assumed or inherited. Column-level grants are independently checked.
CREATE FUNCTION queue_runtime.has_queue_relation_access(login name) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH RECURSIVE protected_relation(oid) AS (
        SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname IN ('underway', 'queue_runtime') AND c.relkind IN ('r','p','v','m','f','S')
        UNION
        SELECT w.ev_class FROM protected_relation pr
        JOIN pg_catalog.pg_depend d ON d.refclassid = 'pg_class'::regclass AND d.refobjid = pr.oid
        JOIN pg_catalog.pg_rewrite w ON d.classid = 'pg_rewrite'::regclass AND d.objid = w.oid
    ), reachable_role AS (
        SELECT oid FROM pg_catalog.pg_roles WHERE pg_has_role(login, oid, 'MEMBER')
    )
    SELECT EXISTS (
        SELECT 1 FROM protected_relation p CROSS JOIN reachable_role r
        JOIN pg_catalog.pg_class c ON c.oid = p.oid
        WHERE CASE WHEN c.relkind = 'S' THEN
            has_sequence_privilege(r.oid, p.oid, 'USAGE, SELECT, UPDATE')
        ELSE
            has_table_privilege(r.oid, p.oid, 'SELECT, INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER')
            OR has_any_column_privilege(r.oid, p.oid, 'SELECT, INSERT, UPDATE, REFERENCES')
        END
    ) OR EXISTS (
        SELECT 1 FROM reachable_role r JOIN pg_catalog.pg_roles role ON role.oid = r.oid
        WHERE role.rolsuper OR role.rolbypassrls OR role.rolcreaterole
        OR EXISTS (
            SELECT 1 FROM pg_catalog.pg_namespace n WHERE n.nspname IN ('underway', 'queue_runtime')
            AND has_schema_privilege(r.oid, n.oid, 'CREATE')
        )
    )
$$;

-- The authority relation must actually be an authenticated, owner-only foreign
-- table, never a restored or locally manufactured approval mirror. The dedicated
-- server cannot be used for another relation that reads before the provisioning fence.
CREATE FUNCTION queue_runtime.valid_authority_source(login name) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT EXISTS (
        SELECT 1
        FROM pg_catalog.pg_foreign_table ft
        JOIN pg_catalog.pg_class c ON c.oid = ft.ftrelid
        JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
        JOIN pg_catalog.pg_foreign_server s ON s.oid = ft.ftserver
        JOIN pg_catalog.pg_foreign_data_wrapper fdw ON fdw.oid = s.srvfdw
        JOIN pg_catalog.pg_user_mappings m ON m.srvid = s.oid AND m.umuser = c.relowner
        WHERE n.nspname = 'queue_runtime' AND c.relname = 'current_approval'
        AND c.relowner = (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = current_user)
        AND s.srvowner = c.relowner AND s.srvname = 'queue_authority'
        AND fdw.fdwname = 'postgres_fdw'
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_foreign_table other
            WHERE other.ftserver = s.oid AND other.ftrelid <> ft.ftrelid)
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_user_mappings other
            WHERE other.srvid = s.oid AND other.umuser <> c.relowner)
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles r WHERE pg_has_role(login, r.oid, 'MEMBER')
            AND (has_server_privilege(r.oid, s.oid, 'USAGE')
                OR has_foreign_data_wrapper_privilege(r.oid, fdw.oid, 'USAGE')))
        AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(ft.ftoptions)
            WHERE option_name = 'schema_name' AND option_value = 'queue_approval')
        AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(ft.ftoptions)
            WHERE option_name = 'table_name' AND option_value = 'current_approval')
        AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(m.umoptions)
            WHERE option_name = 'user' AND option_value <> '')
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(m.umoptions)
            WHERE option_name = 'password_required' AND option_value <> 'true')
        -- Network authority connections verify the provisioned endpoint's certificate.
        -- The deterministic fixture uses explicitly pinned loopback on this server
        -- and a separate database, with an authenticated reader login.
        AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
            WHERE option_name NOT IN ('host', 'port', 'dbname', 'sslmode', 'sslrootcert', 'connect_timeout'))
        AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
            WHERE option_name = 'dbname' AND option_value <> current_database())
        AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
            WHERE option_name = 'host' AND option_value <> '')
        AND (
            EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
                WHERE option_name = 'sslmode' AND option_value = 'verify-full')
            OR (
                EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
                    WHERE option_name = 'host' AND option_value = '127.0.0.1')
                AND EXISTS (SELECT 1 FROM pg_catalog.pg_options_to_table(s.srvoptions)
                    WHERE option_name = 'port' AND option_value = current_setting('port'))
            )
        )
    )
$$;

-- The authority's foreign relation is a SELECT-only view, owned and authenticated outside
-- the served database. Reading the view locks the remote approval record until the local
-- transaction ends. It returns installation_id, login_name, revision, digest, admission_open.
-- Failure to reach the authority, including missing foreign mapping, aborts admission.
CREATE FUNCTION queue_runtime.assert_current(expected_installation uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
    approved queue_runtime.local_approval%ROWTYPE;
    independent record;
    actual bytea;
    baseline jsonb;
BEGIN
    IF current_setting('transaction_isolation') <> 'read committed' THEN
        RAISE EXCEPTION 'queue operations require read committed transactions' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO STRICT installed FROM queue_runtime.installation WHERE singleton FOR SHARE;
    IF installed.installation_id IS DISTINCT FROM expected_installation
       OR installed.cutover_revision <> 1 OR NOT installed.complete THEN
        RAISE EXCEPTION 'queue cutover is incomplete or incorrect' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO STRICT approved FROM queue_runtime.local_approval
        WHERE login_name = session_user FOR SHARE;
    IF NOT approved.admission_open THEN
        RAISE EXCEPTION 'queue provisioning admission is closed' USING ERRCODE = '42501';
    END IF;
    IF NOT queue_runtime.valid_authority_source(session_user) THEN
        RAISE EXCEPTION 'queue authority is not an authenticated foreign source' USING ERRCODE = '42501';
    END IF;
    SELECT a.revision, a.digest, a.admission_open INTO STRICT independent
        FROM queue_runtime.current_approval a
        WHERE a.installation_id = installed.installation_id AND a.login_name = session_user;
    baseline := queue_runtime.effective_baseline(session_user);
    actual := sha256(convert_to(baseline::text, 'UTF8'));
    IF independent.admission_open IS DISTINCT FROM true
       OR independent.revision IS DISTINCT FROM approved.revision
       OR independent.digest IS DISTINCT FROM approved.digest
       OR actual IS DISTINCT FROM approved.digest
       OR baseline -> 'routines' IS DISTINCT FROM queue_runtime.expected_routines(session_user)
       OR queue_runtime.has_queue_relation_access(session_user) THEN
        RAISE EXCEPTION 'queue provisioning is not currently approved' USING ERRCODE = '42501';
    END IF;
END
$$;

CREATE FUNCTION queue_runtime.ready(expected_installation uuid) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    PERFORM queue_runtime.assert_current(expected_installation);
    RETURN true;
END
$$;

-- Registering the queue does not establish authority to enqueue or process its tasks.
CREATE FUNCTION queue_runtime.register(queue_name text) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installation uuid;
BEGIN
    SELECT i.installation_id INTO STRICT installation FROM queue_runtime.installation i;
    PERFORM queue_runtime.assert_current(installation);
    IF NOT EXISTS (SELECT 1 FROM queue_runtime.binding b WHERE b.login_name = session_user
        AND b.queue_name = register.queue_name AND b.operation = 'register' AND b.scope = 'global') THEN
        RAISE EXCEPTION 'queue registration is not authorized' USING ERRCODE = '42501';
    END IF;
    INSERT INTO underway.task_queue(name) VALUES (queue_name) ON CONFLICT (name) DO NOTHING;
END
$$;

REVOKE ALL ON ALL TABLES IN SCHEMA queue_runtime FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA queue_runtime FROM PUBLIC;

-- Legacy writers are fenced before adding canonical identity or serving any fixed operation.
-- NULL canonical_input denotes a task that has not yet been independently reconciled.
ALTER TABLE underway.task
    ADD COLUMN canonical_organization_id uuid,
    ADD COLUMN canonical_input jsonb,
    ADD COLUMN active_attempt integer,
    ADD COLUMN lease_id uuid,
    ADD COLUMN lease_expires_at timestamptz,
    ADD CONSTRAINT protected_task_lease_consistent CHECK (
        (active_attempt IS NULL AND lease_id IS NULL AND lease_expires_at IS NULL)
        OR (active_attempt IS NOT NULL AND lease_id IS NOT NULL AND lease_expires_at IS NOT NULL
            AND state = 'in_progress')
    );

CREATE INDEX protected_task_identity_idx
    ON underway.task (task_queue_name, canonical_organization_id, canonical_input)
    WHERE canonical_input IS NOT NULL;

CREATE FUNCTION queue_runtime.is_tenant_queue(queue_name text) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_name IN ('pipeline.stage_entry', 'privacy.delete_objects', 'privacy.deliver_notice',
        'privacy.sweep_organization', 'privacy.recover_key_notices', 'storage.delete_due_objects',
        'messaging.deliver', 'screening.turn', 'webhooks.dispatch')
$$;

-- Return only after the binding, committed cutover, and current independent approval have
-- been checked. For tenant claims, NULL organization requests explicit fleet authority.
CREATE FUNCTION queue_runtime.assert_binding(queue_name text, operation text, organization uuid)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installation uuid;
    tenant_queue boolean;
BEGIN
    SELECT i.installation_id INTO STRICT installation FROM queue_runtime.installation i;
    PERFORM queue_runtime.assert_current(installation);
    tenant_queue := queue_runtime.is_tenant_queue(queue_name);
    IF NOT EXISTS (
        SELECT 1 FROM queue_runtime.binding b
        WHERE b.login_name = session_user AND b.queue_name = assert_binding.queue_name
        AND b.operation = assert_binding.operation
        AND CASE WHEN tenant_queue THEN
            b.scope = 'fleet' OR (b.scope = 'organization' AND b.organization_id = organization)
        ELSE b.scope = 'global' AND organization IS NULL END
    ) THEN
        RAISE EXCEPTION 'queue operation is not authorized' USING ERRCODE = '42501';
    END IF;
END
$$;

-- Canonical input must agree with the stored tenant identity and the Underway job envelope.
-- Protected dispatch never returns unverified legacy input.
CREATE FUNCTION queue_runtime.is_canonical_uuid(value text) RETURNS boolean
LANGUAGE sql IMMUTABLE STRICT SET search_path = pg_catalog, pg_temp AS $$
    SELECT value ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
$$;

CREATE FUNCTION queue_runtime.canonical(task underway.task) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT task.canonical_input IS NOT NULL
        AND queue_runtime.is_canonical_uuid(task.input ->> 'job_id')
        AND task.input = jsonb_build_object('job_id', task.input ->> 'job_id', 'step_index', 0,
            'step_input', task.canonical_input)
        AND CASE WHEN queue_runtime.is_tenant_queue(task.task_queue_name) THEN
            task.canonical_organization_id IS NOT NULL
            AND task.canonical_input ->> 'organization_id' = task.canonical_organization_id::text
        ELSE task.canonical_organization_id IS NULL END
        AND CASE task.task_queue_name
        WHEN 'pipeline.stage_entry' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'transition_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'transition_id', task.canonical_input ->> 'transition_id')
        WHEN 'webhooks.dispatch' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'delivery_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'delivery_id', task.canonical_input ->> 'delivery_id')
        WHEN 'privacy.delete_objects' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'erasure_request_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'erasure_request_id', task.canonical_input ->> 'erasure_request_id')
        WHEN 'privacy.deliver_notice' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'business_unit_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'candidate_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'attempt_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'business_unit_id', task.canonical_input ->> 'business_unit_id',
                'candidate_id', task.canonical_input ->> 'candidate_id', 'attempt_id', task.canonical_input ->> 'attempt_id')
        WHEN 'messaging.deliver' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'message_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'message_id', task.canonical_input ->> 'message_id')
        WHEN 'screening.turn' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'session_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'trigger_message_id')
            AND jsonb_typeof(task.canonical_input -> 'turn') = 'number'
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'session_id', task.canonical_input ->> 'session_id', 'turn', task.canonical_input -> 'turn',
                'trigger_message_id', task.canonical_input ->> 'trigger_message_id')
        ELSE CASE WHEN queue_runtime.is_tenant_queue(task.task_queue_name) THEN
            task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id)
        ELSE task.canonical_input = '{}'::jsonb END END
$$;

CREATE FUNCTION queue_runtime.acquire_task(queue_name text, organization uuid, reclaim boolean)
RETURNS TABLE(task_id uuid, payload jsonb, attempt_number integer, token uuid, expires_at timestamptz,
              execution_timeout interval, heartbeat interval)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task underway.task%ROWTYPE;
    prior underway.task_attempt%ROWTYPE;
    now_at timestamptz;
    attempts bigint;
    next_attempt integer;
    next_token uuid;
    next_expiry timestamptz;
BEGIN
    PERFORM queue_runtime.assert_binding(queue_name, CASE WHEN reclaim THEN 'reclaim' ELSE 'claim' END, organization);
    SELECT t.* INTO task FROM underway.task t
        WHERE t.task_queue_name = acquire_task.queue_name
        AND (organization IS NULL OR t.canonical_organization_id = organization)
        AND queue_runtime.canonical(t)
        AND t.created_at + t.delay <= clock_timestamp()
        AND CASE WHEN reclaim THEN t.state = 'in_progress' AND t.active_attempt IS NOT NULL
                AND t.lease_expires_at <= clock_timestamp()
            ELSE t.state = 'pending' AND t.active_attempt IS NULL END
        AND (SELECT count(*) FROM underway.task_attempt a WHERE a.task_queue_name = t.task_queue_name
            AND a.task_id = t.id) < (t.retry_policy).max_attempts
        ORDER BY t.priority DESC, t.created_at, t.id LIMIT 1 FOR UPDATE SKIP LOCKED;
    IF NOT FOUND THEN RETURN; END IF;

    -- Lock order is always task, then its current attempt. Recheck after both locks.
    IF reclaim THEN
        SELECT a.* INTO prior FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
            AND a.task_id = task.id AND a.attempt_number = task.active_attempt FOR UPDATE;
        IF NOT FOUND OR prior.state <> 'in_progress' OR prior.completed_at IS NOT NULL THEN RETURN; END IF;
    END IF;
    now_at := clock_timestamp();
    SELECT count(*), COALESCE(max(a.attempt_number), 0) + 1 INTO attempts, next_attempt
        FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name AND a.task_id = task.id;
    IF task.task_queue_name <> queue_name OR (organization IS NOT NULL AND task.canonical_organization_id <> organization)
       OR NOT queue_runtime.canonical(task) OR task.created_at + task.delay > now_at
       OR attempts >= (task.retry_policy).max_attempts THEN RETURN; END IF;
    IF reclaim THEN
        IF task.state <> 'in_progress' OR task.active_attempt IS DISTINCT FROM prior.attempt_number
            OR task.lease_expires_at > now_at THEN RETURN; END IF;
        UPDATE underway.task_attempt a SET state = 'failed', completed_at = now_at, updated_at = now_at,
            error_message = 'lease expired' WHERE a.task_queue_name = task.task_queue_name
            AND a.task_id = task.id AND a.attempt_number = prior.attempt_number;
    ELSIF task.state <> 'pending' OR task.active_attempt IS NOT NULL OR EXISTS (
        SELECT 1 FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
        AND a.task_id = task.id AND a.state = 'in_progress'
    ) THEN RETURN;
    END IF;

    next_token := gen_random_uuid();
    next_expiry := now_at + least(task.heartbeat, task.timeout);
    INSERT INTO underway.task_attempt (task_queue_name, task_id, attempt_number, started_at, updated_at)
        VALUES (task.task_queue_name, task.id, next_attempt, now_at, now_at);
    UPDATE underway.task t SET state = 'in_progress', active_attempt = next_attempt, lease_id = next_token,
        lease_expires_at = next_expiry, last_attempt_at = now_at, last_heartbeat_at = now_at, updated_at = now_at
        WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
    RETURN QUERY SELECT task.id, task.canonical_input, next_attempt, next_token, next_expiry, task.timeout, task.heartbeat;
END
$$;

CREATE FUNCTION queue_runtime.claim(queue_name text, organization uuid)
RETURNS TABLE(task_id uuid, payload jsonb, attempt_number integer, token uuid, expires_at timestamptz,
              execution_timeout interval, heartbeat interval)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT * FROM queue_runtime.acquire_task(queue_name, organization, false)
$$;

CREATE FUNCTION queue_runtime.reclaim(queue_name text, organization uuid)
RETURNS TABLE(task_id uuid, payload jsonb, attempt_number integer, token uuid, expires_at timestamptz,
              execution_timeout interval, heartbeat interval)
LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT * FROM queue_runtime.acquire_task(queue_name, organization, true)
$$;

CREATE FUNCTION queue_runtime.change_lease(queue_name text, organization uuid, task_id uuid,
    attempt_number integer, token uuid, operation text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task underway.task%ROWTYPE;
    attempt underway.task_attempt%ROWTYPE;
    now_at timestamptz;
    retry_count bigint;
    retry_delay interval;
    next_state underway.task_state;
BEGIN
    PERFORM queue_runtime.assert_binding(queue_name, operation, organization);
    SELECT t.* INTO task FROM underway.task t WHERE t.task_queue_name = change_lease.queue_name
        AND t.id = change_lease.task_id AND t.canonical_organization_id IS NOT DISTINCT FROM organization
        AND queue_runtime.canonical(t) FOR UPDATE;
    IF NOT FOUND OR task.state <> 'in_progress' OR task.active_attempt IS DISTINCT FROM attempt_number
        OR task.lease_id IS DISTINCT FROM token THEN RETURN false; END IF;
    SELECT a.* INTO attempt FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
        AND a.task_id = task.id AND a.attempt_number = task.active_attempt FOR UPDATE;
    IF NOT FOUND OR attempt.state <> 'in_progress' OR attempt.completed_at IS NOT NULL THEN RETURN false; END IF;
    now_at := clock_timestamp();
    -- An expired lease refuses every change, a failure included, and neither row changes: the
    -- attempt is then reclaimed. The worker therefore fails a budget overrun before the lease ends.
    IF task.lease_expires_at <= now_at THEN RETURN false; END IF;
    IF operation = 'renew' THEN
        UPDATE underway.task t SET lease_expires_at = least(now_at + task.heartbeat, attempt.started_at + task.timeout),
            last_heartbeat_at = now_at, updated_at = now_at WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
        RETURN true;
    END IF;
    IF operation = 'defer' THEN
        -- A deferral parks the task without charging an attempt: the attempt row is removed so the
        -- attempt count and the next attempt number ignore it, and the task retries after a short delay.
        UPDATE underway.task t SET state = 'pending', active_attempt = NULL, lease_id = NULL,
            lease_expires_at = NULL, completed_at = NULL,
            delay = greatest(task.delay, now_at - task.created_at + interval '5 seconds'), updated_at = now_at
            WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
        DELETE FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
            AND a.task_id = task.id AND a.attempt_number = attempt.attempt_number;
        RETURN true;
    END IF;
    IF operation = 'complete' THEN
        next_state := 'succeeded';
    ELSIF operation = 'fail' THEN
        SELECT count(*) INTO retry_count FROM underway.task_attempt a
            WHERE a.task_queue_name = task.task_queue_name AND a.task_id = task.id;
        IF retry_count < (task.retry_policy).max_attempts THEN
            next_state := 'pending';
            retry_delay := LEAST((task.retry_policy).max_interval_ms::double precision,
                (task.retry_policy).initial_interval_ms * power((task.retry_policy).backoff_coefficient, retry_count - 1))
                * interval '1 millisecond';
        ELSE next_state := 'failed'; END IF;
    ELSE RAISE EXCEPTION 'unknown lease transition' USING ERRCODE = '42501'; END IF;
    UPDATE underway.task_attempt a SET state = CASE WHEN next_state = 'succeeded' THEN 'succeeded'::underway.task_state
        ELSE 'failed'::underway.task_state END, completed_at = now_at, updated_at = now_at
        WHERE a.task_queue_name = task.task_queue_name AND a.task_id = task.id AND a.attempt_number = task.active_attempt;
    UPDATE underway.task t SET state = next_state, active_attempt = NULL, lease_id = NULL, lease_expires_at = NULL,
        completed_at = CASE WHEN next_state = 'pending' THEN NULL ELSE now_at END,
        delay = CASE WHEN next_state = 'pending' THEN greatest(task.delay, now_at - task.created_at + retry_delay)
            ELSE task.delay END, updated_at = now_at
        WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
    RETURN true;
END
$$;

CREATE FUNCTION queue_runtime.renew(queue_name text, organization uuid, task_id uuid, attempt_number integer, token uuid)
RETURNS boolean LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.change_lease(queue_name, organization, task_id, attempt_number, token, 'renew')
$$;
CREATE FUNCTION queue_runtime.complete(queue_name text, organization uuid, task_id uuid, attempt_number integer, token uuid)
RETURNS boolean LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.change_lease(queue_name, organization, task_id, attempt_number, token, 'complete')
$$;
CREATE FUNCTION queue_runtime.fail(queue_name text, organization uuid, task_id uuid, attempt_number integer, token uuid)
RETURNS boolean LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.change_lease(queue_name, organization, task_id, attempt_number, token, 'fail')
$$;
CREATE FUNCTION queue_runtime.defer(queue_name text, organization uuid, task_id uuid, attempt_number integer, token uuid)
RETURNS boolean LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.change_lease(queue_name, organization, task_id, attempt_number, token, 'defer')
$$;

CREATE FUNCTION queue_runtime.stage_entry_recovery_eligible(organization uuid, transition uuid)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF organization IS NULL OR transition IS NULL THEN
        RAISE EXCEPTION 'typed identity is required' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('pipeline.stage_entry', 'recovery', organization);
    RETURN NOT EXISTS (SELECT 1 FROM underway.task t WHERE t.task_queue_name = 'pipeline.stage_entry'
        AND t.canonical_organization_id = organization AND queue_runtime.canonical(t)
        AND t.canonical_input = jsonb_build_object('organization_id', organization, 'transition_id', transition)
        AND (t.state = 'pending' OR (t.state = 'in_progress' AND t.active_attempt IS NOT NULL
            AND EXISTS (SELECT 1 FROM underway.task_attempt a WHERE a.task_queue_name = t.task_queue_name
                AND a.task_id = t.id AND a.attempt_number = t.active_attempt
                AND a.state = 'in_progress' AND a.completed_at IS NULL)
            AND (t.lease_expires_at > clock_timestamp() OR (SELECT count(*) FROM underway.task_attempt a
                WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id) < (t.retry_policy).max_attempts))));
END
$$;

REVOKE ALL ON ALL FUNCTIONS IN SCHEMA queue_runtime FROM PUBLIC;

CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA public;

CREATE TABLE queue_runtime.producer_key (
    login_name name NOT NULL REFERENCES queue_runtime.local_approval(login_name),
    generation uuid NOT NULL,
    mac_key bytea NOT NULL CHECK (octet_length(mac_key) = 32),
    PRIMARY KEY (login_name, generation)
);
CREATE TABLE queue_runtime.stage_entry_permit (
    login_name name NOT NULL,
    transaction_id xid8 NOT NULL,
    organization_id uuid NOT NULL,
    transition_id uuid NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('create', 'release', 'move', 'recovery')),
    used boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (login_name, transaction_id, organization_id, transition_id)
);
CREATE TABLE queue_runtime.stage_entry_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    execution_timeout interval NOT NULL CHECK (execution_timeout > interval '0')
);

-- Owner-only. Sets the one execution budget every stage-entry task is enqueued with.
CREATE FUNCTION queue_runtime.set_stage_entry_policy(execution_timeout interval) RETURNS void
LANGUAGE sql SET search_path = pg_catalog, pg_temp AS $$
    INSERT INTO queue_runtime.stage_entry_policy AS p (singleton, execution_timeout)
        VALUES (true, execution_timeout)
        ON CONFLICT (singleton) DO UPDATE SET execution_timeout = EXCLUDED.execution_timeout
$$;

CREATE FUNCTION queue_runtime.mac_field(value text) RETURNS bytea
LANGUAGE sql IMMUTABLE STRICT SET search_path = pg_catalog, pg_temp AS $$
    SELECT int4send(octet_length(convert_to(value, 'UTF8'))) || convert_to(value, 'UTF8')
$$;

CREATE FUNCTION queue_runtime.authorize_stage_entry(organization uuid, transition uuid, purpose text,
    generation uuid, proof bytea)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installation uuid;
    key_material bytea;
    expected bytea;
    different integer := 0;
    xid xid8;
    prior_organization text;
BEGIN
    IF organization IS NULL OR transition IS NULL OR purpose IS NULL
       OR purpose NOT IN ('create', 'release', 'move', 'recovery')
       OR proof IS NULL OR octet_length(proof) <> 32 THEN
        RAISE EXCEPTION 'invalid stage-entry authorization' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('pipeline.stage_entry', 'enqueue', organization);
    IF purpose = 'recovery' THEN
        PERFORM queue_runtime.assert_binding('pipeline.stage_entry', 'recovery', organization);
    END IF;
    SELECT i.installation_id INTO STRICT installation FROM queue_runtime.installation i;
    SELECT k.mac_key INTO STRICT key_material FROM queue_runtime.producer_key k
        WHERE k.login_name = session_user AND k.generation = authorize_stage_entry.generation;
    xid := pg_current_xact_id();
    expected := public.hmac(
        queue_runtime.mac_field('veytor.queue.stage-entry.v1') || queue_runtime.mac_field(installation::text)
        || queue_runtime.mac_field(generation::text) || queue_runtime.mac_field(session_user::text)
        || queue_runtime.mac_field(organization::text) || queue_runtime.mac_field('pipeline.stage_entry')
        || queue_runtime.mac_field(transition::text) || queue_runtime.mac_field(purpose)
        || queue_runtime.mac_field(xid::text), key_material, 'sha256');
    FOR i IN 0..31 LOOP
        different := different | (get_byte(expected, i) # get_byte(proof, i));
    END LOOP;
    IF different <> 0 THEN RAISE EXCEPTION 'invalid stage-entry authorization' USING ERRCODE = '42501'; END IF;
    prior_organization := current_setting('talvoro.organization_id', true);
    PERFORM set_config('talvoro.organization_id', organization::text, true);
    IF NOT EXISTS (SELECT 1 FROM public.stage_transitions st WHERE st.organization_id = organization AND st.id = transition) THEN
        RAISE EXCEPTION 'invalid stage-entry identity' USING ERRCODE = '42501';
    END IF;
    PERFORM set_config('talvoro.organization_id', COALESCE(prior_organization, ''), true);
    INSERT INTO queue_runtime.stage_entry_permit (login_name, transaction_id, organization_id, transition_id, purpose)
        VALUES (session_user, xid, organization, transition, purpose);
END
$$;

CREATE FUNCTION queue_runtime.enqueue_stage_entry(organization uuid, transition uuid) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task_id uuid;
    payload jsonb;
    task_timeout interval;
    prior_organization text;
BEGIN
    IF organization IS NULL OR transition IS NULL THEN
        RAISE EXCEPTION 'invalid stage-entry identity' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('pipeline.stage_entry', 'enqueue', organization);
    prior_organization := current_setting('talvoro.organization_id', true);
    PERFORM set_config('talvoro.organization_id', organization::text, true);
    IF NOT EXISTS (SELECT 1 FROM public.stage_transitions st WHERE st.organization_id = organization AND st.id = transition) THEN
        RAISE EXCEPTION 'invalid stage-entry identity' USING ERRCODE = '42501';
    END IF;
    PERFORM set_config('talvoro.organization_id', COALESCE(prior_organization, ''), true);
    -- Every enqueue needs a single-use permit minted by the trusted producer in this
    -- transaction. An organization binding authorizes scope, never the operation itself, and a
    -- permit from another transaction, login, organization, transition or purpose never matches.
    UPDATE queue_runtime.stage_entry_permit p SET used = true WHERE p.login_name = session_user
        AND p.transaction_id = pg_current_xact_id() AND p.organization_id = organization
        AND p.transition_id = transition AND NOT p.used;
    IF NOT FOUND THEN RAISE EXCEPTION 'stage-entry authorization is required' USING ERRCODE = '42501'; END IF;
    SELECT p.execution_timeout INTO STRICT task_timeout FROM queue_runtime.stage_entry_policy p WHERE singleton;
    payload := jsonb_build_object('organization_id', organization, 'transition_id', transition);
    task_id := gen_random_uuid();
    INSERT INTO underway.task (id, task_queue_name, input, timeout, retry_policy, canonical_organization_id, canonical_input)
        VALUES (task_id, 'pipeline.stage_entry', jsonb_build_object('job_id',task_id,'step_index',0,'step_input',payload),
            task_timeout, ROW(6,30000,900000,2.0)::underway.task_retry_policy, organization, payload);
END
$$;

-- Webhook dispatch (ADR 0020 B3): the typed work identity is the delivery ID, and every
-- enqueue needs a single-use permit proven in the gate operation's own transaction.
CREATE TABLE queue_runtime.webhook_permit (
    login_name name NOT NULL,
    transaction_id xid8 NOT NULL,
    organization_id uuid NOT NULL,
    delivery_id uuid NOT NULL,
    used boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (login_name, transaction_id, organization_id, delivery_id)
);

CREATE FUNCTION queue_runtime.authorize_webhook_dispatch(organization uuid, delivery uuid,
    generation uuid, proof bytea)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installation uuid;
    key_material bytea;
    expected bytea;
    different integer := 0;
    xid xid8;
    prior_organization text;
BEGIN
    IF organization IS NULL OR delivery IS NULL OR proof IS NULL OR octet_length(proof) <> 32 THEN
        RAISE EXCEPTION 'invalid webhook authorization' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('webhooks.dispatch', 'enqueue', organization);
    SELECT i.installation_id INTO STRICT installation FROM queue_runtime.installation i;
    SELECT k.mac_key INTO STRICT key_material FROM queue_runtime.producer_key k
        WHERE k.login_name = session_user AND k.generation = authorize_webhook_dispatch.generation;
    xid := pg_current_xact_id();
    expected := public.hmac(
        queue_runtime.mac_field('veytor.queue.webhook-dispatch.v1') || queue_runtime.mac_field(installation::text)
        || queue_runtime.mac_field(generation::text) || queue_runtime.mac_field(session_user::text)
        || queue_runtime.mac_field(organization::text) || queue_runtime.mac_field('webhooks.dispatch')
        || queue_runtime.mac_field(delivery::text) || queue_runtime.mac_field(xid::text),
        key_material, 'sha256');
    FOR i IN 0..31 LOOP
        different := different | (get_byte(expected, i) # get_byte(proof, i));
    END LOOP;
    IF different <> 0 THEN RAISE EXCEPTION 'invalid webhook authorization' USING ERRCODE = '42501'; END IF;
    prior_organization := current_setting('talvoro.organization_id', true);
    PERFORM set_config('talvoro.organization_id', organization::text, true);
    IF NOT EXISTS (SELECT 1 FROM public.webhook_deliveries d WHERE d.organization_id = organization AND d.id = delivery) THEN
        RAISE EXCEPTION 'invalid webhook delivery identity' USING ERRCODE = '42501';
    END IF;
    PERFORM set_config('talvoro.organization_id', COALESCE(prior_organization, ''), true);
    INSERT INTO queue_runtime.webhook_permit (login_name, transaction_id, organization_id, delivery_id)
        VALUES (session_user, xid, organization, delivery);
END
$$;

CREATE FUNCTION queue_runtime.enqueue_webhook_dispatch(organization uuid, delivery uuid, wait interval)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task_id uuid;
    payload jsonb;
BEGIN
    IF organization IS NULL OR delivery IS NULL OR wait IS NULL OR wait < interval '0' THEN
        RAISE EXCEPTION 'invalid webhook delivery identity' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('webhooks.dispatch', 'enqueue', organization);
    UPDATE queue_runtime.webhook_permit p SET used = true WHERE p.login_name = session_user
        AND p.transaction_id = pg_current_xact_id() AND p.organization_id = organization
        AND p.delivery_id = delivery AND NOT p.used;
    IF NOT FOUND THEN RAISE EXCEPTION 'webhook authorization is required' USING ERRCODE = '42501'; END IF;
    payload := jsonb_build_object('organization_id', organization, 'delivery_id', delivery);
    task_id := gen_random_uuid();
    INSERT INTO underway.task (id, task_queue_name, input, timeout, delay, retry_policy, canonical_organization_id, canonical_input)
        VALUES (task_id, 'webhooks.dispatch', jsonb_build_object('job_id',task_id,'step_index',0,'step_input',payload),
            interval '1 minute', wait, ROW(6,30000,900000,2.0)::underway.task_retry_policy, organization, payload);
END
$$;

-- Legacy cutover. Only the migration identity (the owner) executes these routines; they are
-- never granted to a serving login. Serving stays closed until `complete_cutover` commits.
CREATE TABLE queue_runtime.quarantine (
    task_id uuid PRIMARY KEY,
    reason text NOT NULL,
    resolution text CHECK (resolution IN ('retired')),
    resolved_at timestamptz,
    CHECK ((resolution IS NULL) = (resolved_at IS NULL))
);

CREATE FUNCTION queue_runtime.is_known_queue(queue_name text) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.is_tenant_queue(queue_name) OR queue_name IN ('pipeline.stage_entry',
        'privacy.deliver_notice', 'system.noop', 'llm.purge_rate_windows',
        'privacy.retention_sweep', 'storage.enqueue_due_deletions', 'screening.expire_sweep',
        'webhooks.recovery', 'webhooks.retention')
$$;

-- Promote each legacy pending task whose envelope proves its identity; quarantine every
-- running, unknown or ambiguous one. Safe to repeat. Returns (promoted, quarantined).
CREATE FUNCTION queue_runtime.reconcile_legacy(expected_installation uuid)
RETURNS TABLE (promoted bigint, quarantined bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
    legacy underway.task%ROWTYPE;
    step jsonb;
    org uuid;
BEGIN
    promoted := 0;
    quarantined := 0;
    SELECT * INTO STRICT installed FROM queue_runtime.installation WHERE singleton FOR UPDATE;
    IF installed.installation_id IS DISTINCT FROM expected_installation OR installed.complete THEN
        RAISE EXCEPTION 'queue cutover is not open for reconciliation' USING ERRCODE = '42501';
    END IF;
    FOR legacy IN SELECT t.* FROM underway.task t
        WHERE t.canonical_input IS NULL AND t.state IN ('pending', 'in_progress')
        AND NOT EXISTS (SELECT 1 FROM queue_runtime.quarantine q WHERE q.task_id = t.id)
        ORDER BY t.created_at, t.id FOR UPDATE
    LOOP
        IF legacy.state = 'in_progress' THEN
            INSERT INTO queue_runtime.quarantine(task_id, reason) VALUES (legacy.id, 'running legacy task');
            quarantined := quarantined + 1;
            CONTINUE;
        END IF;
        BEGIN
            IF NOT queue_runtime.is_known_queue(legacy.task_queue_name)
               OR jsonb_typeof(legacy.input -> 'step_input') IS DISTINCT FROM 'object' THEN
                RAISE EXCEPTION 'unverifiable' USING ERRCODE = 'P0001';
            END IF;
            step := legacy.input -> 'step_input';
            org := CASE WHEN queue_runtime.is_tenant_queue(legacy.task_queue_name)
                AND queue_runtime.is_canonical_uuid(step ->> 'organization_id')
                THEN (step ->> 'organization_id')::uuid END;
            UPDATE underway.task SET canonical_input = step, canonical_organization_id = org
                WHERE id = legacy.id;
            IF NOT queue_runtime.canonical((SELECT t FROM underway.task t WHERE t.id = legacy.id)) THEN
                RAISE EXCEPTION 'unverifiable' USING ERRCODE = 'P0001';
            END IF;
            promoted := promoted + 1;
        EXCEPTION WHEN SQLSTATE 'P0001' THEN
            INSERT INTO queue_runtime.quarantine(task_id, reason)
                VALUES (legacy.id, 'identity, input or queue cannot be verified');
            quarantined := quarantined + 1;
        END;
    END LOOP;
    RETURN NEXT;
END
$$;

-- Retire one quarantined task explicitly. Work is regenerated only by an authorized domain
-- operation, never by promoting quarantined input.
CREATE FUNCTION queue_runtime.retire_quarantined(expected_installation uuid, quarantined_task uuid)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
BEGIN
    SELECT * INTO STRICT installed FROM queue_runtime.installation WHERE singleton FOR UPDATE;
    IF installed.installation_id IS DISTINCT FROM expected_installation OR installed.complete THEN
        RAISE EXCEPTION 'queue cutover is not open for reconciliation' USING ERRCODE = '42501';
    END IF;
    PERFORM 1 FROM queue_runtime.quarantine q
        WHERE q.task_id = quarantined_task AND q.resolution IS NULL FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no unresolved quarantine for the task' USING ERRCODE = '42501';
    END IF;
    UPDATE underway.task SET state = 'cancelled', completed_at = now(), updated_at = now()
        WHERE id = quarantined_task AND canonical_input IS NULL;
    UPDATE queue_runtime.quarantine SET resolution = 'retired', resolved_at = now()
        WHERE task_id = quarantined_task;
END
$$;

-- Commit cutover completion for the installation and revision under the exclusive fence.
CREATE FUNCTION queue_runtime.complete_cutover(expected_installation uuid, revision bigint)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
BEGIN
    SELECT * INTO STRICT installed FROM queue_runtime.installation WHERE singleton FOR UPDATE;
    IF installed.installation_id IS DISTINCT FROM expected_installation
       OR installed.cutover_revision IS DISTINCT FROM complete_cutover.revision THEN
        RAISE EXCEPTION 'cutover installation or revision mismatch' USING ERRCODE = '42501';
    END IF;
    IF EXISTS (SELECT 1 FROM queue_runtime.quarantine q WHERE q.resolution IS NULL)
       OR EXISTS (SELECT 1 FROM underway.task t WHERE t.state = 'in_progress'
            AND t.active_attempt IS NULL)
       OR EXISTS (SELECT 1 FROM underway.task t WHERE t.state IN ('pending', 'in_progress')
            AND NOT queue_runtime.canonical(t)) THEN
        RAISE EXCEPTION 'queue cutover has unresolved legacy work' USING ERRCODE = '42501';
    END IF;
    UPDATE queue_runtime.installation SET complete = true WHERE singleton;
END
$$;

REVOKE ALL ON ALL TABLES IN SCHEMA queue_runtime FROM PUBLIC;
REVOKE ALL ON ALL FUNCTIONS IN SCHEMA queue_runtime FROM PUBLIC;

-- Assessment queue upgrade
-- Apply this section as the owner in one transaction on an existing installation.
-- Existing grants, bindings, approvals, cutover state and queued work are retained.
ALTER TABLE queue_runtime.binding DROP CONSTRAINT binding_queue_name_check,
    ADD CONSTRAINT binding_queue_name_check CHECK (queue_name IN (
        'system.noop', 'llm.purge_rate_windows', 'privacy.delete_objects',
        'privacy.sweep_organization', 'privacy.retention_sweep', 'privacy.recover_key_notices',
        'privacy.deliver_notice', 'storage.delete_due_objects', 'storage.enqueue_due_deletions',
        'pipeline.stage_entry', 'messaging.deliver', 'screening.turn', 'screening.expire_sweep',
        'webhooks.dispatch', 'webhooks.recovery', 'webhooks.retention',
        'assessments.invitation_email', 'assessments.finalize', 'assessments.sweep', 'assessments.overdue'
    ));

CREATE OR REPLACE FUNCTION queue_runtime.expected_routines(login name) RETURNS jsonb
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    WITH inventory(operation, signature) AS (VALUES
        ('register', 'queue_runtime.register(text)'),
        ('claim', 'queue_runtime.claim(text, uuid)'),
        ('reclaim', 'queue_runtime.reclaim(text, uuid)'),
        ('renew', 'queue_runtime.renew(text, uuid, uuid, integer, uuid)'),
        ('complete', 'queue_runtime.complete(text, uuid, uuid, integer, uuid)'),
        ('fail', 'queue_runtime.fail(text, uuid, uuid, integer, uuid)'),
        ('defer', 'queue_runtime.defer(text, uuid, uuid, integer, uuid)')
    ), signatures(signature) AS (
        SELECT 'queue_runtime.ready(uuid)'
        UNION SELECT i.signature FROM inventory i JOIN queue_runtime.binding b ON b.operation = i.operation
            WHERE b.login_name = login
        UNION SELECT 'queue_runtime.stage_entry_recovery_eligible(uuid, uuid)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'recovery'
        UNION SELECT 'queue_runtime.enqueue_stage_entry(uuid, uuid)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.authorize_stage_entry(uuid, uuid, text, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'pipeline.stage_entry' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.enqueue_webhook_dispatch(uuid, uuid, interval)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'webhooks.dispatch' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.authorize_webhook_dispatch(uuid, uuid, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'webhooks.dispatch' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.assessment_recovery_eligible(uuid, uuid, bigint, integer)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'assessments.invitation_email' AND b.operation = 'recovery'
        UNION SELECT 'queue_runtime.enqueue_assessment_invitation(uuid, uuid, bigint, integer, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'assessments.invitation_email' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.enqueue_assessment_finalization(uuid, uuid, bigint, boolean, uuid, bytea)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name = 'assessments.finalize' AND b.operation = 'enqueue'
        UNION SELECT 'queue_runtime.schedule_assessment(text)' FROM queue_runtime.binding b
            WHERE b.login_name = login AND b.queue_name IN ('assessments.sweep', 'assessments.overdue') AND b.operation = 'schedule'
    ) SELECT jsonb_agg(signature ORDER BY signature) FROM signatures
$$;

CREATE OR REPLACE FUNCTION queue_runtime.is_tenant_queue(queue_name text) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_name IN ('pipeline.stage_entry', 'privacy.delete_objects', 'privacy.deliver_notice',
        'privacy.sweep_organization', 'privacy.recover_key_notices', 'storage.delete_due_objects',
        'messaging.deliver', 'screening.turn', 'webhooks.dispatch', 'assessments.invitation_email', 'assessments.finalize')
$$;

CREATE OR REPLACE FUNCTION queue_runtime.is_known_queue(queue_name text) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT queue_runtime.is_tenant_queue(queue_name) OR queue_name IN ('pipeline.stage_entry',
        'privacy.deliver_notice', 'system.noop', 'llm.purge_rate_windows',
        'privacy.retention_sweep', 'storage.enqueue_due_deletions', 'screening.expire_sweep',
        'webhooks.recovery', 'webhooks.retention', 'assessments.sweep', 'assessments.overdue')
$$;

-- Without this replacement an open cutover would promote legacy assessment tasks, because the
-- queues are now known and their envelopes are canonical.
CREATE OR REPLACE FUNCTION queue_runtime.reconcile_legacy(expected_installation uuid)
RETURNS TABLE (promoted bigint, quarantined bigint)
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installed queue_runtime.installation%ROWTYPE;
    legacy underway.task%ROWTYPE;
    step jsonb;
    org uuid;
BEGIN
    promoted := 0;
    quarantined := 0;
    SELECT * INTO STRICT installed FROM queue_runtime.installation WHERE singleton FOR UPDATE;
    IF installed.installation_id IS DISTINCT FROM expected_installation OR installed.complete THEN
        RAISE EXCEPTION 'queue cutover is not open for reconciliation' USING ERRCODE = '42501';
    END IF;
    FOR legacy IN SELECT t.* FROM underway.task t
        WHERE t.canonical_input IS NULL AND t.state IN ('pending', 'in_progress')
        AND NOT EXISTS (SELECT 1 FROM queue_runtime.quarantine q WHERE q.task_id = t.id)
        ORDER BY t.created_at, t.id FOR UPDATE
    LOOP
        IF legacy.state = 'in_progress' THEN
            INSERT INTO queue_runtime.quarantine(task_id, reason) VALUES (legacy.id, 'running legacy task');
            quarantined := quarantined + 1;
            CONTINUE;
        END IF;
        BEGIN
            -- An assessment envelope cannot prove the individual dispatch, scope,
            -- due time or retry history. Retire it and regenerate authorized work.
            IF legacy.task_queue_name IN ('assessments.invitation_email', 'assessments.finalize',
                'assessments.sweep', 'assessments.overdue') THEN
                INSERT INTO queue_runtime.quarantine(task_id, reason)
                    VALUES (legacy.id, 'legacy assessment dispatch lacks independent evidence');
                quarantined := quarantined + 1;
                CONTINUE;
            END IF;
            IF NOT queue_runtime.is_known_queue(legacy.task_queue_name)
               OR jsonb_typeof(legacy.input -> 'step_input') IS DISTINCT FROM 'object' THEN
                RAISE EXCEPTION 'unverifiable' USING ERRCODE = 'P0001';
            END IF;
            step := legacy.input -> 'step_input';
            org := CASE WHEN queue_runtime.is_tenant_queue(legacy.task_queue_name)
                AND queue_runtime.is_canonical_uuid(step ->> 'organization_id')
                THEN (step ->> 'organization_id')::uuid END;
            UPDATE underway.task SET canonical_input = step, canonical_organization_id = org
                WHERE id = legacy.id;
            IF NOT queue_runtime.canonical((SELECT t FROM underway.task t WHERE t.id = legacy.id)) THEN
                RAISE EXCEPTION 'unverifiable' USING ERRCODE = 'P0001';
            END IF;
            promoted := promoted + 1;
        EXCEPTION WHEN SQLSTATE 'P0001' THEN
            INSERT INTO queue_runtime.quarantine(task_id, reason)
                VALUES (legacy.id, 'identity, input or queue cannot be verified');
            quarantined := quarantined + 1;
        END;
    END LOOP;
    RETURN NEXT;
END
$$;

CREATE OR REPLACE FUNCTION queue_runtime.canonical(task underway.task) RETURNS boolean
LANGUAGE sql STABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT task.canonical_input IS NOT NULL
        AND queue_runtime.is_canonical_uuid(task.input ->> 'job_id')
        AND task.input = jsonb_build_object('job_id', task.input ->> 'job_id', 'step_index', 0,
            'step_input', task.canonical_input)
        AND CASE WHEN queue_runtime.is_tenant_queue(task.task_queue_name) THEN
            task.canonical_organization_id IS NOT NULL
            AND task.canonical_input ->> 'organization_id' = task.canonical_organization_id::text
        ELSE task.canonical_organization_id IS NULL END
        AND CASE task.task_queue_name
        WHEN 'assessments.finalize' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'submission_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'submission_id', task.canonical_input ->> 'submission_id')
        WHEN 'assessments.invitation_email' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'submission_id')
            AND CASE WHEN task.canonical_input ->> 'signing_generation' ~ '^[1-9][0-9]{0,18}$'
                AND task.canonical_input ->> 'link_version' ~ '^[1-9][0-9]{0,9}$'
                THEN (task.canonical_input ->> 'signing_generation')::numeric <= 9223372036854775807
                    AND (task.canonical_input ->> 'link_version')::numeric <= 2147483647
                ELSE false END
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'submission_id', task.canonical_input ->> 'submission_id',
                'signing_generation', task.canonical_input -> 'signing_generation',
                'link_version', task.canonical_input -> 'link_version')
            AND jsonb_typeof(task.canonical_input -> 'signing_generation') = 'number'
            AND jsonb_typeof(task.canonical_input -> 'link_version') = 'number'
        WHEN 'pipeline.stage_entry' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'transition_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'transition_id', task.canonical_input ->> 'transition_id')
        WHEN 'webhooks.dispatch' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'delivery_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'delivery_id', task.canonical_input ->> 'delivery_id')
        WHEN 'privacy.delete_objects' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'erasure_request_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'erasure_request_id', task.canonical_input ->> 'erasure_request_id')
        WHEN 'privacy.deliver_notice' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'business_unit_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'candidate_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'attempt_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'business_unit_id', task.canonical_input ->> 'business_unit_id',
                'candidate_id', task.canonical_input ->> 'candidate_id', 'attempt_id', task.canonical_input ->> 'attempt_id')
        WHEN 'messaging.deliver' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'message_id')
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'message_id', task.canonical_input ->> 'message_id')
        WHEN 'screening.turn' THEN
            queue_runtime.is_canonical_uuid(task.canonical_input ->> 'session_id')
            AND queue_runtime.is_canonical_uuid(task.canonical_input ->> 'trigger_message_id')
            AND jsonb_typeof(task.canonical_input -> 'turn') = 'number'
            AND task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id,
                'session_id', task.canonical_input ->> 'session_id', 'turn', task.canonical_input -> 'turn',
                'trigger_message_id', task.canonical_input ->> 'trigger_message_id')
        ELSE CASE WHEN queue_runtime.is_tenant_queue(task.task_queue_name) THEN
            task.canonical_input = jsonb_build_object('organization_id', task.canonical_organization_id)
        ELSE task.canonical_input = '{}'::jsonb END END
$$;

CREATE OR REPLACE FUNCTION queue_runtime.change_lease(queue_name text, organization uuid, task_id uuid,
    attempt_number integer, token uuid, operation text)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task underway.task%ROWTYPE;
    attempt underway.task_attempt%ROWTYPE;
    now_at timestamptz;
    retry_count bigint;
    retry_delay interval;
    next_state underway.task_state;
BEGIN
    PERFORM queue_runtime.assert_binding(queue_name, operation, organization);
    SELECT t.* INTO task FROM underway.task t WHERE t.task_queue_name = change_lease.queue_name
        AND t.id = change_lease.task_id AND t.canonical_organization_id IS NOT DISTINCT FROM organization
        AND queue_runtime.canonical(t) FOR UPDATE;
    IF NOT FOUND OR task.state <> 'in_progress' OR task.active_attempt IS DISTINCT FROM attempt_number
        OR task.lease_id IS DISTINCT FROM token THEN RETURN false; END IF;
    SELECT a.* INTO attempt FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
        AND a.task_id = task.id AND a.attempt_number = task.active_attempt FOR UPDATE;
    IF NOT FOUND OR attempt.state <> 'in_progress' OR attempt.completed_at IS NOT NULL THEN RETURN false; END IF;
    now_at := clock_timestamp();
    -- An expired lease refuses every change, a failure included, and neither row changes: the
    -- attempt is then reclaimed. The worker therefore fails a budget overrun before the lease ends.
    IF task.lease_expires_at <= now_at THEN RETURN false; END IF;
    IF operation = 'renew' THEN
        UPDATE underway.task t SET lease_expires_at = least(now_at + task.heartbeat, attempt.started_at + task.timeout),
            last_heartbeat_at = now_at, updated_at = now_at WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
        RETURN true;
    END IF;
    IF operation = 'defer' THEN
        -- ADR 0008 retires a key-off dispatch. The pending issuance is the durable
        -- recovery record, and no retry or delivery attempt is charged.
        IF task.task_queue_name = 'assessments.invitation_email' THEN
            UPDATE underway.task t SET state = 'cancelled', active_attempt = NULL, lease_id = NULL,
                lease_expires_at = NULL, completed_at = now_at, updated_at = now_at
                WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
            DELETE FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
                AND a.task_id = task.id AND a.attempt_number = attempt.attempt_number;
            RETURN true;
        END IF;
        -- A deferral parks the task without charging an attempt: the attempt row is removed so the
        -- attempt count and the next attempt number ignore it, and the task retries after a short delay.
        UPDATE underway.task t SET state = 'pending', active_attempt = NULL, lease_id = NULL,
            lease_expires_at = NULL, completed_at = NULL,
            delay = greatest(task.delay, now_at - task.created_at + interval '5 seconds'), updated_at = now_at
            WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
        DELETE FROM underway.task_attempt a WHERE a.task_queue_name = task.task_queue_name
            AND a.task_id = task.id AND a.attempt_number = attempt.attempt_number;
        RETURN true;
    END IF;
    IF operation = 'complete' THEN
        next_state := 'succeeded';
    ELSIF operation = 'fail' THEN
        SELECT count(*) INTO retry_count FROM underway.task_attempt a
            WHERE a.task_queue_name = task.task_queue_name AND a.task_id = task.id;
        IF retry_count < (task.retry_policy).max_attempts THEN
            next_state := 'pending';
            retry_delay := LEAST((task.retry_policy).max_interval_ms::double precision,
                (task.retry_policy).initial_interval_ms * power((task.retry_policy).backoff_coefficient, retry_count - 1))
                * interval '1 millisecond';
        ELSE next_state := 'failed'; END IF;
    ELSE RAISE EXCEPTION 'unknown lease transition' USING ERRCODE = '42501'; END IF;
    UPDATE underway.task_attempt a SET state = CASE WHEN next_state = 'succeeded' THEN 'succeeded'::underway.task_state
        ELSE 'failed'::underway.task_state END, completed_at = now_at, updated_at = now_at
        WHERE a.task_queue_name = task.task_queue_name AND a.task_id = task.id AND a.attempt_number = task.active_attempt;
    UPDATE underway.task t SET state = next_state, active_attempt = NULL, lease_id = NULL, lease_expires_at = NULL,
        completed_at = CASE WHEN next_state = 'pending' THEN NULL ELSE now_at END,
        delay = CASE WHEN next_state = 'pending' THEN greatest(task.delay, now_at - task.created_at + retry_delay)
            ELSE task.delay END, updated_at = now_at
        WHERE t.task_queue_name = task.task_queue_name AND t.id = task.id;
    RETURN true;
END
$$;

CREATE FUNCTION queue_runtime.assessment_recovery_eligible(organization uuid, submission uuid, signing_generation bigint, link_version integer)
RETURNS boolean LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
BEGIN
    IF organization IS NULL OR submission IS NULL OR signing_generation IS NULL OR signing_generation <= 0 OR link_version IS NULL OR link_version <= 0 THEN
        RAISE EXCEPTION 'typed identity is required' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding('assessments.invitation_email', 'recovery', organization);
    RETURN NOT EXISTS (SELECT 1 FROM underway.task t WHERE t.task_queue_name = 'assessments.invitation_email'
        AND t.canonical_organization_id = organization AND queue_runtime.canonical(t)
        AND t.canonical_input = jsonb_build_object('organization_id', organization, 'submission_id', submission,
            'signing_generation', signing_generation, 'link_version', link_version)
        AND (t.state = 'pending' OR (t.state = 'in_progress' AND t.active_attempt IS NOT NULL
            AND EXISTS (SELECT 1 FROM underway.task_attempt a WHERE a.task_queue_name = t.task_queue_name
                AND a.task_id = t.id AND a.attempt_number = t.active_attempt
                AND a.state = 'in_progress' AND a.completed_at IS NULL)
            AND (t.lease_expires_at > clock_timestamp() OR (SELECT count(*) FROM underway.task_attempt a
                WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id) < (t.retry_policy).max_attempts))));
END
$$;

-- Only the two typed producers below can use this verifier. The proof binds the
-- authenticated login and transaction, the queue and every argument affecting work.
CREATE FUNCTION queue_runtime.verify_assessment_proof(organization uuid, queue_name text,
    submission uuid, arguments bytea, generation uuid, proof bytea)
RETURNS void LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    installation uuid;
    key_material bytea;
    expected bytea;
    different integer := 0;
BEGIN
    IF organization IS NULL OR submission IS NULL OR arguments IS NULL OR generation IS NULL
        OR proof IS NULL OR octet_length(proof) <> 32 THEN
        RAISE EXCEPTION 'invalid assessment authorization' USING ERRCODE = '42501';
    END IF;
    PERFORM queue_runtime.assert_binding(queue_name, 'enqueue', organization);
    SELECT i.installation_id INTO STRICT installation FROM queue_runtime.installation i;
    SELECT k.mac_key INTO key_material FROM queue_runtime.producer_key k
        WHERE k.login_name = session_user AND k.generation = verify_assessment_proof.generation;
    IF NOT FOUND THEN RAISE EXCEPTION 'invalid assessment authorization' USING ERRCODE = '42501'; END IF;
    expected := public.hmac(
        queue_runtime.mac_field('veytor.queue.assessments.v1') || queue_runtime.mac_field(installation::text)
        || queue_runtime.mac_field(generation::text) || queue_runtime.mac_field(session_user::text)
        || queue_runtime.mac_field(organization::text) || queue_runtime.mac_field(queue_name)
        || queue_runtime.mac_field(submission::text) || arguments
        || queue_runtime.mac_field(pg_current_xact_id()::text), key_material, 'sha256');
    FOR i IN 0..31 LOOP
        different := different | (get_byte(expected, i) # get_byte(proof, i));
    END LOOP;
    IF different <> 0 THEN RAISE EXCEPTION 'invalid assessment authorization' USING ERRCODE = '42501'; END IF;
END
$$;

CREATE FUNCTION queue_runtime.insert_assessment_task(queue_name text, organization uuid,
    payload jsonb, due_at timestamptz) RETURNS void
LANGUAGE plpgsql SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    task_id uuid := gen_random_uuid();
    now_at timestamptz := clock_timestamp();
BEGIN
    INSERT INTO underway.task (id, task_queue_name, input, created_at, delay, timeout, retry_policy,
        canonical_organization_id, canonical_input)
    VALUES (task_id, queue_name, jsonb_build_object('job_id',task_id,'step_index',0,'step_input',payload),
        now_at, greatest(due_at - now_at, interval '0'), interval '1 minute',
        ROW(5,30000,900000,2.0)::underway.task_retry_policy, organization, payload);
END
$$;

CREATE FUNCTION queue_runtime.enqueue_assessment_invitation(organization uuid, submission uuid,
    signing_generation bigint, link_version integer, generation uuid, proof bytea)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    prior_organization text;
    issuance record;
BEGIN
    PERFORM queue_runtime.verify_assessment_proof(organization, 'assessments.invitation_email', submission,
        queue_runtime.mac_field(signing_generation::text) || queue_runtime.mac_field(link_version::text),
        generation, proof);
    prior_organization := current_setting('talvoro.organization_id', true);
    PERFORM set_config('talvoro.organization_id', organization::text, true);
    SELECT s.organization_id, s.id, s.signing_generation, s.link_version INTO issuance
        FROM public.assessment_submissions s WHERE s.organization_id = organization AND s.id = submission
        AND s.signing_generation = enqueue_assessment_invitation.signing_generation
        AND s.link_version = enqueue_assessment_invitation.link_version
        AND s.invitation_email IN ('pending','sending') AND s.status IN ('invited','started') FOR SHARE;
    IF NOT FOUND THEN RAISE EXCEPTION 'invalid assessment issuance' USING ERRCODE = '42501'; END IF;
    PERFORM set_config('talvoro.organization_id', COALESCE(prior_organization, ''), true);
    PERFORM queue_runtime.insert_assessment_task('assessments.invitation_email', issuance.organization_id,
        jsonb_build_object('organization_id', issuance.organization_id, 'submission_id', issuance.id,
            'signing_generation', issuance.signing_generation, 'link_version', issuance.link_version),
        clock_timestamp());
END
$$;

CREATE FUNCTION queue_runtime.enqueue_assessment_finalization(organization uuid, submission uuid,
    cutoff_micros bigint, deferred boolean, generation uuid, proof bytea)
RETURNS void LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    prior_organization text;
    attempt record;
    due_at timestamptz;
BEGIN
    PERFORM queue_runtime.verify_assessment_proof(organization, 'assessments.finalize', submission,
        queue_runtime.mac_field(cutoff_micros::text) || queue_runtime.mac_field(deferred::text),
        generation, proof);
    prior_organization := current_setting('talvoro.organization_id', true);
    PERFORM set_config('talvoro.organization_id', organization::text, true);
    SELECT s.organization_id, s.id, s.deadline_at + interval '30 seconds' AS cutoff INTO attempt
        FROM public.assessment_submissions s WHERE s.organization_id = organization AND s.id = submission
        AND s.status = 'started' FOR SHARE;
    IF NOT FOUND OR extract(epoch FROM attempt.cutoff) * 1000000 <> cutoff_micros THEN
        RAISE EXCEPTION 'invalid assessment cutoff' USING ERRCODE = '42501';
    END IF;
    PERFORM set_config('talvoro.organization_id', COALESCE(prior_organization, ''), true);
    due_at := CASE WHEN deferred THEN greatest(attempt.cutoff, clock_timestamp()) + interval '1 second'
        ELSE attempt.cutoff END;
    PERFORM queue_runtime.insert_assessment_task('assessments.finalize', attempt.organization_id,
        jsonb_build_object('organization_id', attempt.organization_id, 'submission_id', attempt.id), due_at);
END
$$;

-- A scheduler tick admits at most one task per UTC window across all workers.
-- The fixed schedule and the new task commit together. A missed tick catches up once.
CREATE FUNCTION queue_runtime.schedule_assessment(queue_name text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    cadence interval;
    cron text;
    window_start timestamptz;
BEGIN
    PERFORM queue_runtime.assert_binding(queue_name, 'schedule', NULL);
    CASE queue_name
        WHEN 'assessments.sweep' THEN cadence := interval '5 minutes'; cron := '0 */5 * * * *';
        WHEN 'assessments.overdue' THEN cadence := interval '1 minute'; cron := '0 * * * * *';
        ELSE RAISE EXCEPTION 'invalid assessment schedule' USING ERRCODE = '42501';
    END CASE;
    window_start := date_bin(cadence, clock_timestamp(), '2000-01-01 00:00:00+00'::timestamptz);
    INSERT INTO underway.task_schedule AS existing (task_queue_name, schedule, timezone, input, updated_at)
        VALUES (queue_name, cron, 'UTC', '{}'::jsonb, window_start)
    ON CONFLICT (task_queue_name) DO UPDATE SET schedule = excluded.schedule, timezone = excluded.timezone,
        input = excluded.input, updated_at = excluded.updated_at
        WHERE existing.updated_at < excluded.updated_at;
    IF NOT FOUND THEN RETURN false; END IF;
    PERFORM queue_runtime.insert_assessment_task(queue_name, NULL, '{}'::jsonb, clock_timestamp());
    RETURN true;
END
$$;

REVOKE ALL ON FUNCTION queue_runtime.verify_assessment_proof(uuid,text,uuid,bytea,uuid,bytea),
    queue_runtime.insert_assessment_task(text,uuid,jsonb,timestamptz),
    queue_runtime.assessment_recovery_eligible(uuid,uuid,bigint,integer),
    queue_runtime.enqueue_assessment_invitation(uuid,uuid,bigint,integer,uuid,bytea),
    queue_runtime.enqueue_assessment_finalization(uuid,uuid,bigint,boolean,uuid,bytea),
    queue_runtime.schedule_assessment(text) FROM PUBLIC;
