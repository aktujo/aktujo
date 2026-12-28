#!/bin/sh
# SPDX-License-Identifier: AGPL-3.0-or-later
# Runs once, when PostgreSQL creates its data directory: the owner of the tables, who brings them up to date when the
# server starts, and the role the server works as, which gets its rights then. The superuser is for administration only.
# The passwords are quoted by psql (:'name').
set -eu
psql -v ON_ERROR_STOP=1 --username postgres --dbname postgres \
    -v owner_password="$AKTUJO_OWNER_PASSWORD" -v password="$AKTUJO_DATABASE_PASSWORD" <<'SQL'
CREATE ROLE aktujo_owner LOGIN PASSWORD :'owner_password';
CREATE ROLE aktujo LOGIN PASSWORD :'password';
CREATE DATABASE aktujo OWNER aktujo_owner;
REVOKE ALL ON DATABASE aktujo FROM PUBLIC;
GRANT CONNECT ON DATABASE aktujo TO aktujo;
SQL
