#!/usr/bin/env bash
# SPDX-License-Identifier: AGPL-3.0-or-later
# Starts an image for the first time, the way someone running deploy/compose.yaml does, and uses it: the first
# organisation, its administrator signs in, a PDF and a picture are added and read, and all of it is there again after the
# containers were made anew. The licences of everything in the image are looked for, too.
#
#   scripts/image-check.sh [IMAGE]
#
# IMAGE is an image of this checkout (default aktujo:local, from `docker build -t aktujo:local .`). Needs Docker with
# Compose, curl, jq and openssl; publishes on 127.0.0.1:$HTTP_PORT (18174 unless set), and leaves nothing behind.
set -euo pipefail

image=${1:-aktujo:local}
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
port=${HTTP_PORT:-18174}
host=docs.localhost
base="http://$host:$port"
address=ada@example.org
password=$(openssl rand -hex 16)

compose() { docker compose -p aktujo-image-check --project-directory "$work" --env-file "$work/.env" "$@"; }
cleanup() {
    status=$?
    if [ "$status" != 0 ]; then compose logs --tail 50 >&2 || true; fi
    compose down -v --remove-orphans >/dev/null 2>&1 || true
    rm -rf "$work"
}
trap cleanup EXIT
step() { printf '== %s\n' "$*"; }
fail() { printf 'FAILED: %s\n' "$*" >&2; exit 1; }
web() { curl -fsS --resolve "$host:$port:127.0.0.1" "$@"; }
api() { # METHOD PATH [curl's arguments]
    local method=$1 path=$2
    shift 2
    web -X "$method" -H "Authorization: Bearer $token" "$base/aktujo/api/v1$path" "$@"
}
start() {
    compose up -d
    for _ in $(seq 1 120); do
        web "$base/readyz" >/dev/null 2>&1 && return 0
        sleep 1
    done
    fail "the server did not get ready"
}
sign_in() {
    token=$(jq -n --arg address "$address" --arg password "$password" '$ARGS.named' \
        | web -H 'Content-Type: application/json' -d @- "$base/v1/sessions" | jq -r .token)
}
add() { # NAME MEDIA-TYPE FILE: the document
    api POST "/spaces/$space/documents?name=$1" -H "Content-Type: $2" --data-binary "@$3" | jq -r .document
}
is_read() { # DOCUMENT WORDS: waits until it was read, and looks for the words in its text
    local reading=
    for _ in $(seq 1 180); do
        reading=$(api GET "/spaces/$space/documents/$1" | jq -r .reading)
        case "$reading" in waiting | reading) sleep 1 ;; *) break ;; esac
    done
    [ "$reading" = "done" ] || fail "reading $2: $reading"
    api GET "/spaces/$space/documents/$1/text" | jq -r '.[].text' | grep -F "$2" >/dev/null || fail "$2 was not read"
}

cp "$root/deploy/compose.yaml" "$root/deploy/server.toml" "$root/deploy/postgres-init.sh" "$work/"
chmod 755 "$work"
{
    echo "AKTUJO_IMAGE=$image"
    echo "AKTUJO_PORT=$port"
    # Another network than the compose file's own, so that the check does not collide with a server already running.
    echo "AKTUJO_SUBNET=172.31.75.0/24"
    echo "AKTUJO_PUBLIC_URL=$base"
    echo "KERNOID__HTTP__PUBLIC_SCHEME=http"
    echo "KERNOID__HTTP__PUBLIC_PORT=$port"
    echo "AKTUJO_MAIN_KEY=$(openssl rand -hex 32)"
    for name in POSTGRES_PASSWORD AKTUJO_OWNER_PASSWORD AKTUJO_DATABASE_PASSWORD; do echo "$name=$(openssl rand -hex 24)"; done
} >"$work/.env"

step "the licences of what is in $image"
docker run --rm "$image" licenses >"$work/licences"
for name in "Rust's standard library" "Space Mono"; do
    grep -qxF "$name" "$work/licences" || fail "the program does not print the licence of $name"
done
container=$(docker create "$image")
docker export "$container" | tar -xf - -C "$work" usr/share/doc usr/share/common-licenses var/lib/dpkg/status.d
docker rm "$container" >/dev/null
cmp "$root/LICENSE" "$work/usr/share/doc/aktujo/LICENSE"
for text in licenses.txt web-app-licenses.txt; do
    grep -q "WITHOUT WARRANT" "$work/usr/share/doc/aktujo/$text" || fail "$text has no licences in it"
done

step "$image starts"
compose run --rm -T aktujo set-up --config /etc/aktujo/server.toml \
    --organisation "Our office" --administrator "$address" --name Ada >"$work/set-up.txt"
start
jq -n --arg token "$(grep -o '#.*' "$work/set-up.txt" | tail -n 1 | tr -d '#[:space:]')" --arg password "$password" \
    '$ARGS.named' | web -o /dev/null -H 'Content-Type: application/json' -d @- "$base/v1/password-links/redeem"
sign_in
web "$base/aktujo/" | grep -qi '<script' || fail "no web app"
space=$(api POST /spaces -H 'Content-Type: application/json' -d '{"name": "Archive"}' | jq -r .id)

step "a PDF, and its page as a picture"
{
    printf '%%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n'
    printf '2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n'
    printf '3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Contents 4 0 R /Resources '
    printf '<< /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>\nendobj\n'
    printf '4 0 obj\n<< /Length 49 >>\nstream\nBT /F 24 Tf 72 700 Td (Invoice 42 of May) Tj ET  \nendstream\nendobj\n'
    printf 'trailer\n<< /Root 1 0 R /Size 5 >>\n%%%%EOF\n'
} >"$work/invoice.pdf"
pdf=$(add invoice.pdf application/pdf "$work/invoice.pdf")
is_read "$pdf" "Invoice 42 of May"
api GET "/spaces/$space/documents/$pdf/versions/1/pages/0" >"$work/page.png"
picture=$(add page.png image/png "$work/page.png")
is_read "$picture" "Invoice 42"

step "the same after the containers were made anew"
compose down
start
sign_in
api GET "/spaces/$space/documents/$pdf/versions/1/file" | cmp - "$work/invoice.pdf" || fail "the PDF is another"
is_read "$picture" "Invoice 42"
[ "$(docker inspect --format '{{.RestartCount}} {{.State.OOMKilled}}' "$(compose ps -q aktujo)")" = "0 false" ] \
    || fail "the server was started again"

echo "$image: OK"
