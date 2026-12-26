-- Only a role that writes the consent ledger writes the consent notice minimums
-- (docs/adr/0012-talent-pool-search-and-rediscovery.md section 5).
--
-- 20261228000100 granted SELECT, INSERT, and UPDATE on consent_notice_minimums to every role
-- that can read privacy_consents, so a read-only reporting role could change a minimum. This
-- takes INSERT and UPDATE back from every grantee, except the owner, that has no INSERT on the
-- ledger. SELECT stays. The serving role inserts into the ledger, so it keeps the three
-- privileges of its startup upsert.

DO $$
DECLARE
    grantee_name text;
BEGIN
    FOR grantee_name IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE c.oid = 'consent_notice_minimums'::regclass
          AND a.grantee <> c.relowner
          AND NOT has_table_privilege(r.oid, 'public.privacy_consents', 'INSERT')
    LOOP
        EXECUTE format('REVOKE INSERT, UPDATE ON consent_notice_minimums FROM %I', grantee_name);
    END LOOP;
END
$$;

-- PUBLIC is no role of pg_roles.
REVOKE INSERT, UPDATE ON consent_notice_minimums FROM PUBLIC;
