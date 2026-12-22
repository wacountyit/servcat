#!/bin/bash
# Backs up the database and the uploaded files (attachments and logos) to
# BACKUP_DIR, and deletes all but the newest BACKUP_KEEP of each. Settings are
# in backup-lib.sh. To run it every night, see "Backups" in SECURITY.md.
set -euo pipefail
. "$(dirname "$0")/backup-lib.sh"
BACKUP_KEEP=${BACKUP_KEEP:-14}
[[ $BACKUP_KEEP =~ ^[1-9][0-9]*$ ]] || fail "BACKUP_KEEP must be a number above 0"

umask 077
mkdir -p "$BACKUP_DIR"
STAMP=$(date +"%Y-%m-%d_%H-%M-%S")
DB_FILE="$BACKUP_DIR/servcat-$STAMP.sql.xz"
UPLOADS_FILE="$BACKUP_DIR/servcat-$STAMP.uploads.tar.xz"
DB_NAME=$(env_value DB_NAME)

# A backup only gets its real name once it's complete, so one that failed
# halfway is never kept or counted.
trap 'rm -f "$DB_FILE.partial" "$UPLOADS_FILE.partial"' EXIT

# The database first: every file it mentions is then in the second archive.
in_db mariadb-dump --single-transaction --quick -u root "$DB_NAME" | xz > "$DB_FILE.partial"
uploads_tar -cf - . | xz > "$UPLOADS_FILE.partial"
mv "$UPLOADS_FILE.partial" "$UPLOADS_FILE"
mv "$DB_FILE.partial" "$DB_FILE"

# The names sort by date.
for kind in sql.xz uploads.tar.xz; do
    find "$BACKUP_DIR" -maxdepth 1 -type f -name "servcat-????-??-??_??-??-??.$kind" \
        | sort -r | tail -n +$((BACKUP_KEEP + 1)) | xargs -r -d '\n' rm --
done

echo "Backup complete: $DB_FILE and $UPLOADS_FILE"
