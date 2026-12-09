#!/usr/bin/env bash
# Set up the unprivileged user arch-ci.yml runs cargo as, inside the
# `archlinux:base-devel` container (which runs every step as root).
#
# Tests that spawn daemons or check the sender of a signal behave differently
# as root, so the suites must run as an ordinary user, as they do on a
# developer's Arch machine. Installs `as-builder`, which runs a command as that
# user with its own HOME and the rustup proxies on PATH, keeping the rest of
# the step's environment (GH_TOKEN, CARGO_*, GITHUB_*).
set -euo pipefail

user=builder
home="/home/$user"

id "$user" >/dev/null 2>&1 || useradd -m "$user"
chown -R "$user:$user" "$GITHUB_WORKSPACE"

cat > /usr/local/bin/as-builder <<WRAPPER
#!/usr/bin/env bash
exec runuser -u $user -- env HOME=$home USER=$user LOGNAME=$user \\
  PATH="$home/.cargo/bin:\$PATH" "\$@"
WRAPPER
chmod 755 /usr/local/bin/as-builder
