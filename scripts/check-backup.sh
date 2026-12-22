#!/bin/bash
# Proves the newest backup (or the one given) can be restored, by restoring
# it into a temporary database container with no network. Never touches the
# real database. Exits with an error if anything is wrong.
set -euo pipefail
. "$(dirname "$0")/backup-lib.sh"
MAX_AGE_HOURS=${MAX_AGE_HOURS:-48}

DB_FILE=${1:-}
if [ -z "$DB_FILE" ]; then
    [ -d "$BACKUP_DIR" ] || fail "there's no $BACKUP_DIR"
    DB_FILE=$(find "$BACKUP_DIR" -maxdepth 1 -type f -name 'servcat-*.sql.xz' | sort | tail -n 1)
    [ -n "$DB_FILE" ] || fail "no backups in $BACKUP_DIR"
    age=$((($(date +%s) - $(stat -c %Y "$DB_FILE")) / 3600))
    [ "$age" -lt "$MAX_AGE_HOURS" ] || fail "the newest backup, $DB_FILE, is $age hours old"
fi
UPLOADS_FILE="${DB_FILE%.sql.xz}.uploads.tar.xz"
[ -f "$UPLOADS_FILE" ] || fail "$UPLOADS_FILE is missing"
echo "Checking $DB_FILE"

# Its password never leaves this machine: the container has no network.
box=$(docker run -d --network none -e MARIADB_ALLOW_EMPTY_ROOT_PASSWORD=1 -e MARIADB_DATABASE=check "$DB_IMAGE")
files=$(mktemp)
errors=$(mktemp)
trap 'docker rm -fv "$box" > /dev/null; rm -f "$files" "$errors"' EXIT
for attempt in $(seq 120); do
    docker exec "$box" healthcheck.sh --connect --innodb_initialized > /dev/null 2>&1 && break
    [ "$attempt" -lt 120 ] || fail "the temporary database didn't start"
    sleep 1
done

sql() { docker exec -i "$box" mariadb -u root -N -B check "$@"; }
# On an error it repeats the whole statement, which is people's data.
xz -dc "$DB_FILE" | sql 2> "$errors" || fail "the database can't be restored: $(grep -a '^ERROR' "$errors" | cut -c1-300)"

migrations=$(sql -e "SELECT COUNT(*) FROM _sqlx_migrations WHERE success")
users=$(sql -e "SELECT COUNT(*) FROM users")
[ "$migrations" -gt 0 ] && [ "$users" -gt 0 ] || fail "the restored database is empty"
# The end of the audit log is there, and matches what ServCat recorded.
broken=$(sql -e "SELECT COUNT(*) FROM audit_chain c LEFT JOIN audit_log l \
    ON l.seq = c.seq AND l.hash = c.hash WHERE c.seq > 0 AND l.id IS NULL")
[ "$broken" = 0 ] || fail "the restored audit log is missing its newest entry"

xz -dc "$UPLOADS_FILE" | tar -tf - > "$files" || fail "$UPLOADS_FILE can't be read"
missing=0
while IFS= read -r path; do
    grep -qxF -e "./$path" "$files" || { echo "missing file: $path" >&2; missing=$((missing + 1)); }
done < <(sql -e "SELECT storage_path FROM intake_uploads")
[ "$missing" = 0 ] || fail "$missing attachments aren't in the backup"

echo "OK: $users users, $(sql -e "SELECT COUNT(*) FROM workflow_instances") requests," \
    "$(sql -e "SELECT COUNT(*) FROM intake_uploads") attachments, $migrations migrations."
