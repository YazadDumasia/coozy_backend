#!/usr/bin/env bash
set -Eeuo pipefail
umask 077

: "${BACKUP_DIR:?set BACKUP_DIR to a dedicated backup mount}"
: "${BACKUP_AGE_RECIPIENT:?set BACKUP_AGE_RECIPIENT to the offline recovery public key}"
: "${PGHOST:?set PostgreSQL connection environment (PGHOST, PGDATABASE, PGUSER)}"
: "${PGDATABASE:?set PGDATABASE}"
: "${PGUSER:?set PGUSER}"

retention_days="${BACKUP_RETENTION_DAYS:-35}"
if [[ ! "$retention_days" =~ ^[1-9][0-9]*$ ]]; then
    printf '%s\n' "BACKUP_RETENTION_DAYS must be a positive integer" >&2
    exit 2
fi

for command_name in age flock pg_dump pg_restore sha256sum; do
    if ! command -v "$command_name" >/dev/null 2>&1; then
        printf 'Required command is missing: %s\n' "$command_name" >&2
        exit 127
    fi
done

mkdir -p -- "$BACKUP_DIR"
exec 9>"$BACKUP_DIR/.backup.lock"
if ! flock -n 9; then
    printf '%s\n' "Another PostgreSQL backup is already running" >&2
    exit 1
fi

find "$BACKUP_DIR" \
    -mindepth 1 \
    -maxdepth 1 \
    -type d \
    -name '.coozy-backup.*' \
    -mtime +1 \
    -exec rm -rf -- {} +

timestamp="$(date -u +%Y%m%dT%H%M%SZ)"
temporary_dir="$(mktemp -d "$BACKUP_DIR/.coozy-backup.XXXXXX")"
cleanup() {
    rm -rf -- "$temporary_dir"
}
trap cleanup EXIT

plain_dump="$temporary_dir/database.dump"
archive_name="coozy_${timestamp}.dump.age"
archive_path="$temporary_dir/$archive_name"

pg_dump \
    --no-password \
    --format=custom \
    --compress=9 \
    --no-owner \
    --no-acl \
    --file="$plain_dump"
pg_restore --list "$plain_dump" >/dev/null
age --encrypt --recipient "$BACKUP_AGE_RECIPIENT" --output "$archive_path" "$plain_dump"
if [[ ! -s "$archive_path" ]]; then
    printf '%s\n' "Encrypted backup archive is empty" >&2
    exit 1
fi
rm -- "$plain_dump"

(
    cd -- "$temporary_dir"
    sha256sum "$archive_name" >"$archive_name.sha256"
)

final_dir="$BACKUP_DIR/$timestamp"
if [[ -e "$final_dir" ]]; then
    printf 'Backup destination already exists: %s\n' "$final_dir" >&2
    exit 1
fi
mv -- "$temporary_dir" "$final_dir"
temporary_dir=""
trap - EXIT

find "$BACKUP_DIR" \
    -mindepth 1 \
    -maxdepth 1 \
    -type d \
    -name '20??????T??????Z' \
    -mtime "+$retention_days" \
    -exec rm -rf -- {} +

printf 'Encrypted and verified PostgreSQL backup: %s/%s\n' "$final_dir" "$archive_name"
