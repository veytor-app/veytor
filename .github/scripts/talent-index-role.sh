#!/usr/bin/env bash
# The talent index role (ADR 0012 section 2), confined by the event trigger of
# docs/deployment/database.md. Only a superuser can create an event trigger and the Rust tests run
# as none, so this runs the documented statements as the service superuser, migrates as
# `talvoro_owner` and asserts each refusal, then that the executor command starts only while the trigger
# is armed. It needs an empty cluster: PGHOST and, for the
# superuser, PGUSER and PGPASSWORD. It creates roles and a database, and removes none of them.
set -euo pipefail

cd "$(dirname "$0")/../.."
export PGDATABASE=talent_index_role
superuser=${PGUSER:?}
superuser_password=${PGPASSWORD:?}
failures=0

as() { # as <role> <psql argument...>: psql connected as that role
  local role=$1 password
  shift
  case $role in
    superuser) role=$superuser password=$superuser_password ;;
    talvoro_index) password=change-me-as-well ;;
    *) password=throwaway ;;
  esac
  PGUSER=$role PGPASSWORD=$password psql -X -q -v ON_ERROR_STOP=1 -v VERBOSITY=verbose "$@"
}

fail() {
  echo "FAIL: $*"
  failures=$((failures + 1))
}

# Both organizations still have their embedding.
intact() { # intact <label>
  local rows
  rows=$(as superuser -Atc 'SELECT count(DISTINCT organization_id) FROM talent_profile_embeddings')
  [ "$rows" = 2 ] || fail "$1: embeddings of $rows organizations are left, not 2"
}

refused() { # refused <role> <message pattern> <statement>
  local output
  if output=$(as "$1" -c "$3" 2>&1); then
    fail "$1 was not refused: $3"
  elif ! grep -qE -- "$2" <<< "$output"; then
    fail "$1 was refused for another reason: $3"$'\n'"$output"
  fi
  intact "$3"
}

PGDATABASE=postgres as superuser \
  -c "CREATE ROLE talvoro_owner LOGIN PASSWORD 'throwaway' NOSUPERUSER NOBYPASSRLS" \
  -c "CREATE ROLE talvoro_api LOGIN PASSWORD 'throwaway' NOSUPERUSER NOBYPASSRLS" \
  -c "CREATE DATABASE $PGDATABASE OWNER talvoro_owner"
# The owner cannot install these.
for extension in vector pg_trgm unaccent pgcrypto btree_gin; do
  as superuser -c "CREATE EXTENSION $extension"
done

# The documented statements, exactly as an operator copies them.
statements=$(awk '
  $0 == "<!-- talent-index-role -->" { marked = 1; next }
  marked && $0 == "```sql" { inside = 1; next }
  inside && $0 == "```" { exit }
  inside' docs/deployment/database.md)
[ -n "$statements" ] || { echo "FAIL: docs/deployment/database.md lacks the talent index role statements"; exit 1; }
as superuser <<< "$statements"

as talvoro_owner -c 'GRANT USAGE ON SCHEMA public TO talvoro_api' \
  -c 'ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO talvoro_api'
for migration in migrations/*.sql; do
  as talvoro_owner --single-transaction -f "$migration" > /dev/null
done

# One embedding for each of two organizations.
for n in 1 2; do
  as superuser > /dev/null <<SQL
INSERT INTO organizations (id, slug, name, created_at)
  VALUES ('00000000-0000-0000-000$n-000000000001', 'org-$n', 'org-$n', now());
INSERT INTO business_units (id, organization_id, name, country_code, currency_code,
    distance_unit, created_at)
  VALUES ('00000000-0000-0000-000$n-000000000002', '00000000-0000-0000-000$n-000000000001',
    'unit', 'US', 'USD', 'mi', now());
INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email, created_by,
    last_activity_at, retention_until, created_at)
  VALUES ('00000000-0000-0000-000$n-000000000003', '00000000-0000-0000-000$n-000000000001',
    '00000000-0000-0000-000$n-000000000002', 'Example Candidate', 'c$n@example.test',
    '{"kind": "user", "id": "00000000-0000-0000-000$n-000000000007"}',
    now(), now() + interval '1 year', now());
INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id, kind,
    object_key, content_kind, size_bytes, sha256, created_at)
  VALUES ('00000000-0000-0000-000$n-000000000004', '00000000-0000-0000-000$n-000000000001',
    '00000000-0000-0000-000$n-000000000002', '00000000-0000-0000-000$n-000000000003', 'resume',
    'key/$n', 'pdf', 10, repeat('a', 64), now());
INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id, document_id,
    status, extractor, parser_version, received_on, created_at)
  VALUES ('00000000-0000-0000-000$n-000000000005', '00000000-0000-0000-000$n-000000000001',
    '00000000-0000-0000-000$n-000000000002', '00000000-0000-0000-000$n-000000000003',
    '00000000-0000-0000-000$n-000000000004', 'pending', 'pdf_text', 'rp1', '2026-01-01', now());
INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
    resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config, search_document,
    skill_keys, experience_months, index_version, built_from_digest, refreshed_at)
  VALUES ('00000000-0000-0000-000$n-000000000006', '00000000-0000-0000-000$n-000000000001',
    '00000000-0000-0000-000$n-000000000002', '00000000-0000-0000-000$n-000000000003',
    '00000000-0000-0000-000$n-000000000005', gen_random_uuid(), gen_random_uuid(), 'english',
    to_tsvector('english', 'rust engineer'), ARRAY['rust'], 24, 1, sha256('inputs'), now());
INSERT INTO talent_profile_embeddings (organization_id, business_unit_id, candidate_id,
    talent_profile_id, text_digest, model, dimensions, config_digest, embedding,
    ai_scoring_grant_id, talent_pool_grant_id)
  VALUES ('00000000-0000-0000-000$n-000000000001', '00000000-0000-0000-000$n-000000000002',
    '00000000-0000-0000-000$n-000000000003', '00000000-0000-0000-000$n-000000000006',
    sha256('text'), 'model', 3, repeat('b', 64), '[1,2,3]', gen_random_uuid(), gen_random_uuid());
SQL
done
intact "the seed rows"

owner=$(as superuser -Atc "SELECT tableowner FROM pg_tables WHERE tablename = 'talent_profile_embeddings'")
[ "$owner" = talvoro_index ] || fail "the embeddings table belongs to $owner, not talvoro_index"

trigger='42501: talvoro_index may only create and drop indexes'
denied='42501: (permission denied|must be owner)'

# Other tables: no change and no row.
for table in privacy_consents audit_logs ai_scoring_audit_logs; do
  refused talvoro_index "$trigger" "ALTER TABLE $table DISABLE TRIGGER ALL"
  refused talvoro_index "$trigger" "GRANT SELECT ON $table TO talvoro_api"
  refused talvoro_index "$denied" "SELECT 1 FROM $table"
done
refused talvoro_index "$denied" 'SELECT 1 FROM candidates'
reachable=$(as superuser -Atc "
  SELECT c.relname || ':' || p.privilege
  FROM pg_class c
  JOIN pg_namespace n ON n.oid = c.relnamespace
  CROSS JOIN unnest(ARRAY['SELECT', 'INSERT', 'UPDATE', 'DELETE', 'TRUNCATE', 'REFERENCES',
      'TRIGGER']) AS p(privilege)
  WHERE n.nspname NOT IN ('pg_catalog', 'information_schema')
    AND c.relkind IN ('r', 'p', 'v', 'm', 'f') AND c.relname <> 'talent_profile_embeddings'
    AND has_schema_privilege('talvoro_index', n.oid, 'USAGE')
    AND has_table_privilege('talvoro_index', c.oid, p.privilege)
  ORDER BY 1")
expected=$(printf 'talent_hnsw_indexes:%s\n' DELETE SELECT UPDATE)
[ "$reachable" = "$expected" ] || fail "talvoro_index reaches:"$'\n'"$reachable"

# Its own table: the event trigger takes back what an owner can do.
table=talent_profile_embeddings
policy=$(as superuser -Atc "SELECT policyname FROM pg_policies WHERE tablename = '$table' LIMIT 1")
[ -n "$policy" ] || fail "$table has no policy"
refused talvoro_index "$trigger" "ALTER TABLE $table NO FORCE ROW LEVEL SECURITY"
refused talvoro_index "$trigger" "ALTER TABLE $table DISABLE ROW LEVEL SECURITY"
refused talvoro_index "$trigger" "CREATE POLICY everyone ON $table USING (true)"
refused talvoro_index "$trigger" "DROP POLICY \"$policy\" ON $table"
refused talvoro_index "$trigger" "GRANT SELECT ON $table TO talvoro_api"
refused talvoro_index "$trigger" "ALTER TABLE $table DISABLE TRIGGER ${table}_no_truncate"
refused talvoro_index "$trigger" "DROP TRIGGER ${table}_no_truncate ON $table"
refused talvoro_index "$denied" "TRUNCATE $table"
refused talvoro_owner "$denied" "TRUNCATE $table"
as superuser -c "CREATE ROLE truncate_holder LOGIN PASSWORD 'throwaway'" \
  -c "GRANT TRUNCATE ON $table TO truncate_holder"
refused truncate_holder "55000: $table cannot be truncated" "TRUNCATE $table"
refused talvoro_api "$denied" "CREATE INDEX talent_api_idx ON $table (model)"

# What the executor needs still works.
as talvoro_index \
  -c "CREATE INDEX CONCURRENTLY talent_kept_idx ON $table
      USING hnsw ((embedding::vector(3)) vector_cosine_ops) WHERE dimensions = 3" \
  -c "DROP INDEX CONCURRENTLY talent_kept_idx" || fail "talvoro_index cannot create and drop an index"

# The executor command starts only while the trigger confines its role.
cargo build --locked -p ats-api --no-default-features
# The command as talvoro_index, stopped after 60 seconds. An array, not a function: `$!` of a
# background start is then the process itself, so `kill` leaves no executor behind.
executor=(env
  "TALENT_INDEX_DDL_DATABASE_URL=postgres://talvoro_index:change-me-as-well@$PGHOST:${PGPORT:-5432}/$PGDATABASE"
  TALENT_INDEX_EXECUTOR_POLL_SECONDS=1
  timeout 60 cargo run -q --locked -p ats-api --no-default-features -- talent-index-executor)

as superuser > /dev/null <<SQL
INSERT INTO talent_hnsw_indexes (id, organization_id, business_unit_id, config_digest,
    dimensions, state, created_at, state_changed_at)
  VALUES ('00000000-0000-0000-0001-000000000008', '00000000-0000-0000-0001-000000000001',
    '00000000-0000-0000-0001-000000000002', repeat('b', 64), 768, 'building', now(), now());
SQL
state() { as superuser -Atc 'SELECT state FROM talent_hnsw_indexes'; }
built() { as superuser -Atc "SELECT to_regclass('talent_hnsw_00000000000000000001000000000008') IS NOT NULL"; }

unguarded() { # unguarded <label>: the command exits with its message and builds nothing
  local output status=0
  output=$("${executor[@]}" 2>&1) || status=$?
  [ "$status" = 1 ] && grep -q 'talvoro_index_guard does not confine' <<< "$output" \
    || fail "$1: the executor was not refused (status $status)"$'\n'"$output"
  [ "$(state) $(built)" = "building f" ] || fail "$1: the executor built something"
}

as superuser -c 'ALTER EVENT TRIGGER talvoro_index_guard DISABLE'
unguarded 'a disabled trigger'
as superuser -c 'ALTER EVENT TRIGGER talvoro_index_guard ENABLE REPLICA'
unguarded 'a trigger for replica sessions only'
as superuser -c 'DROP EVENT TRIGGER talvoro_index_guard'
unguarded 'no trigger'
as superuser -c "CREATE EVENT TRIGGER talvoro_index_guard ON ddl_command_start
  WHEN TAG IN ('ALTER TABLE') EXECUTE FUNCTION talvoro_index_guard()"
unguarded 'a trigger with a tag filter'
as superuser -c 'DROP EVENT TRIGGER talvoro_index_guard' \
  -c 'CREATE EVENT TRIGGER talvoro_index_guard ON ddl_command_end
    EXECUTE FUNCTION talvoro_index_guard()'
unguarded 'a trigger on another event'

# Enabled always passes too: the command keeps running and builds the registered index.
as superuser -c 'DROP EVENT TRIGGER talvoro_index_guard' \
  -c 'CREATE EVENT TRIGGER talvoro_index_guard ON ddl_command_start
    EXECUTE FUNCTION talvoro_index_guard()' \
  -c 'ALTER EVENT TRIGGER talvoro_index_guard ENABLE ALWAYS'
for enabled in ALWAYS ORIGIN; do
  [ "$enabled" = ALWAYS ] || as superuser -c 'ALTER EVENT TRIGGER talvoro_index_guard ENABLE' \
    -c 'DROP INDEX talent_hnsw_00000000000000000001000000000008' \
    -c "UPDATE talent_hnsw_indexes SET state = 'building'"
  "${executor[@]}" > executor.log 2>&1 &
  running=$!
  # Every turn is a round trip; the executor polls each second.
  until [ "$(state)" = ready ] || ! kill -0 "$running" 2> /dev/null; do :; done
  [ "$(state) $(built)" = "ready t" ] || fail "enabled $enabled: nothing was built"$'\n'"$(cat executor.log)"
  kill "$running" 2> /dev/null || true
  wait "$running" || true
done
rm -f executor.log

[ "$failures" -eq 0 ] || exit 1
echo "talent index role checks passed"
