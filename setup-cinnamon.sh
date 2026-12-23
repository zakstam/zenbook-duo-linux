#!/usr/bin/env bash
# Installation script for ASUS Zenbook Duo Linux dual-screen management (Cinnamon on X11).
# Installs dependencies, configures udev rules, and installs the
# Rust runtime services.
set -euo pipefail

DUO_SETUP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-${0}}")" && pwd)"
SETUP_SCRIPT_NAME="setup-cinnamon.sh"
DNF_DESKTOP_PACKAGES=(python3-gobject xinput xset gnome-characters)
APT_DESKTOP_PACKAGES=(python3-gi xinput x11-xserver-utils gnome-characters)
PACMAN_DESKTOP_PACKAGES=(python-gobject xorg-xinput xorg-xset gnome-characters)
MANUAL_DESKTOP_DEPENDENCIES_HINT="python3-gi, xinput, xset, gnome-characters (emoji key)"

# shellcheck source=setup-common.sh
source "${DUO_SETUP_DIR}/setup-common.sh"
# Muffin on X11 takes whole-number scales only.
DUO_DEFAULT_SCALE=2
run_duo_setup "$@"
