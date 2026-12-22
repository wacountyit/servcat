#!/bin/bash
# Replaces the database, and the uploaded files if they were backed up with
# it, with a backup made by backup-db.sh.
set -euo pipefail
. "$(dirname "$0")/backup-lib.sh"

DB_FILE=${1:-}
if [ -z "$DB_FILE" ]; then
    echo "Usage: $0 <path-to-backup.sql.xz>"
    exit 1
fi
UPLOADS_FILE="${DB_FILE%.sql.xz}.uploads.tar.xz"
DB_NAME=$(env_value DB_NAME)

# Find out about a damaged file now, not after deleting what's there.
echo "Checking the backup..."
xz -t "$DB_FILE" || fail "$DB_FILE is damaged"
[[ $(xz -dc "$DB_FILE" | tail -n 1) == "-- Dump completed"* ]] || fail "$DB_FILE is incomplete"
if [ -f "$UPLOADS_FILE" ]; then
    xz -t "$UPLOADS_FILE" || fail "$UPLOADS_FILE is damaged"
    what="database '$DB_NAME' and the uploaded files"
else
    what="database '$DB_NAME' (there's no $UPLOADS_FILE, so uploaded files stay as they are)"
fi

echo "About to restore $DB_FILE into $what."
echo "This will DELETE what's there now. ServCat is stopped while it runs."
read -rp "Type 'yes' to continue: " confirm
if [ "$confirm" != "yes" ]; then
    echo "Aborted."
    exit 1
fi

docker stop "$APP_CONTAINER" > /dev/null
trap 'echo "ServCat is still stopped. Once the restore has worked: docker start $APP_CONTAINER" >&2' ERR

# From empty, or tables newer than the backup would stay and stop the
# migrations that create them.
in_db mariadb -u root -e "DROP DATABASE IF EXISTS \`$DB_NAME\`; CREATE DATABASE \`$DB_NAME\`;"
xz -dc "$DB_FILE" | in_db mariadb -u root "$DB_NAME"
if [ -f "$UPLOADS_FILE" ]; then
    docker run --rm --network none --volumes-from "$APP_CONTAINER" --entrypoint find "$DB_IMAGE" \
        /app/data/uploads -mindepth 1 -delete
    xz -dc "$UPLOADS_FILE" | uploads_tar -xpf -
fi

docker start "$APP_CONTAINER" > /dev/null
echo "Restore complete. ServCat is starting."
