#!/usr/bin/env bash
# Pulls main and rebuilds. The GitHub deploy key is pinned to this script
# (forced command), so a leaked key can do nothing but redeploy main.
#
# The repository is private, so the account running this hook needs a read-only
# deploy key for it (and an ~/.ssh/config entry if the key is not the default).
# Override the remote with JAM_REPO_URL if needed.
set -euo pipefail
SRC=/opt/unified-jam-src
REPO="${JAM_REPO_URL:-git@github.com:itsmeadarsh2008/unified-jam-server.git}"
if [ ! -d "$SRC/.git" ]; then
  git clone --depth 1 --branch main "$REPO" "$SRC"
fi
git -C "$SRC" fetch --depth 1 origin main
git -C "$SRC" reset --hard FETCH_HEAD
echo "deploying $(git -C "$SRC" log -1 --format='%h %s')"
DOMAIN="$(cat /etc/bitchord-domain)" bash "$SRC/deploy/setup.sh"
