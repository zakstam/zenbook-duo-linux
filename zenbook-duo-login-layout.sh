#!/usr/bin/env bash
# Copy the user's KWin display layout to the KDE login manager before the
# greeter starts, so the login screen matches the last desktop layout.
set -euo pipefail

home="${ZENBOOK_DUO_HOME:-}"
if [ -z "${home}" ]; then
  exit 0
fi

source_file="${home}/.config/kwinoutputconfig.json"
if [ ! -f "${source_file}" ]; then
  exit 0
fi

for login_user in plasmalogin sddm; do
  if ! id "${login_user}" >/dev/null 2>&1; then
    continue
  fi
  login_home="$(getent passwd "${login_user}" | cut -d: -f6)"
  if [ -z "${login_home}" ]; then
    continue
  fi
  login_group="$(id -gn "${login_user}")"
  destination="${login_home}/.config/kwinoutputconfig.json"
  if [ -f "${destination}" ] && cmp -s "${source_file}" "${destination}"; then
    continue
  fi
  install -d -m 0755 -o "${login_user}" -g "${login_group}" "${login_home}/.config"
  install -m 0644 -o "${login_user}" -g "${login_group}" \
    "${source_file}" "${destination}"
done
