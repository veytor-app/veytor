#!/usr/bin/env bash
# Measurement only: runs the paced settings save of two builds in turn on one machine, each in a
# new database, and records the disk's sync speed and the WAL written while the saves run.
set -euo pipefail
out="$RUNNER_TEMP/volume"
mkdir -p "$out"
order=(old new new old old new)

sample() { # <database> <file>
  while :; do
    psql -d "$1" -AtF, -c "SELECT extract(epoch FROM clock_timestamp()),
      (SELECT coalesce(sum(match_settings_version), 0) FROM jobs),
      wal_records, wal_fpi, wal_bytes, wal_sync, wal_sync_time FROM pg_stat_wal" \
      >>"$2" 2>/dev/null || true
    sleep 2
  done
}

for index in "${!order[@]}"; do
  build="${order[$index]}"
  run="$((index + 1))-$build"
  # The hourly digest sweep starts at minute 17: a run that would meet it waits until it is over.
  minute=$((10#$(date -u +%M)))
  if ((minute >= 9 && minute < 21)); then sleep $(((21 - minute) * 60)); fi

  docker exec "$POSTGRES_CONTAINER" sh -c \
    '"$(pg_config --bindir 2>/dev/null || echo /usr/lib/postgresql/17/bin)"/pg_test_fsync -s 2 -f /var/lib/postgresql/data/fsync-probe' \
    >"$out/$run.fsync.txt" 2>&1 || echo "no fsync probe" >>"$out/$run.fsync.txt"

  database="save_ab_$((index + 1))"
  psql -v ON_ERROR_STOP=1 -q -d talvoro_test -c "CREATE DATABASE $database OWNER talvoro_app"
  psql -v ON_ERROR_STOP=1 -q -d "$database" -c 'CREATE EXTENSION IF NOT EXISTS vector'
  sample "$database" "$out/$run.wal.csv" &
  sampler=$!
  status=0
  DATABASE_URL="${DATABASE_URL%/*}/$database" "$RUNNER_TEMP/target-$build/release/ats-load" \
    run match-ranking --only match_settings_save \
    --api-bin "$RUNNER_TEMP/target-$build/release/ats-api" \
    --report "$out/$run.json" --summary "$out/$run.md" >"$out/$run.log" 2>&1 || status=$?
  kill "$sampler" 2>/dev/null || true
  wait "$sampler" 2>/dev/null || true
  # 1 is a missed budget, which is a result here. Anything else is a broken measurement.
  if ((status > 1)); then
    tail -50 "$out/$run.log"
    exit "$status"
  fi
  psql -q -d talvoro_test -c "DROP DATABASE $database WITH (FORCE)"
done

python3 .github/scripts/save-ab.py "$out" | tee -a "$GITHUB_STEP_SUMMARY"
