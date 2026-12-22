# Shared by backup-db.sh, restore-db.sh and check-backup.sh. Each setting can
# be changed in the environment (for the timers, with `systemctl edit`).

PROJECT_DIR=${SERVCAT_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}
ENV_FILE="$PROJECT_DIR/.env"
BACKUP_DIR=${BACKUP_DIR:-/var/backups/servcat}
DB_CONTAINER=${DB_CONTAINER:-servcat-db}
APP_CONTAINER=${APP_CONTAINER:-servcat-app}
DB_IMAGE=${DB_IMAGE:-mariadb:11}

fail() {
    echo "FAILED: $*" >&2
    exit 1
}

# One value from .env, without exporting every other secret in that file.
env_value() {
    local value
    value=$(grep -E "^$1=" "$ENV_FILE" | tail -n 1 | cut -d '=' -f2-) || true
    value=${value%$'\r'}
    case $value in
        \"*\") value=${value#\"} value=${value%\"} ;;
        \'*\') value=${value#\'} value=${value%\'} ;;
    esac
    [ -n "$value" ] || fail "$1 isn't set in $ENV_FILE"
    printf '%s' "$value"
}

# Runs a command in the database container as root. The password goes in the
# environment, not on the command line, where every user could see it in `ps`.
in_db() {
    MYSQL_PWD=$(env_value DB_ROOT_PASS) docker exec -i -e MYSQL_PWD "$DB_CONTAINER" "$@"
}

# Runs tar on the uploaded files, whether or not the app is running.
uploads_tar() {
    docker run --rm -i --network none --volumes-from "$APP_CONTAINER" \
        --entrypoint tar "$DB_IMAGE" -C /app/data/uploads "$@"
}
