#!/bin/sh
set -eu

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
DAEMON_BIN="$SCRIPT_DIR/darwinited"
PLIST_SRC="$SCRIPT_DIR/com.darwinite.guest.plist"
PLIST_DST="$HOME/Library/LaunchAgents/com.darwinite.guest.plist"
GUI_UID="$(id -u)"

if [ ! -f "$DAEMON_BIN" ]; then
    echo "Error: darwinited binary not found at: $DAEMON_BIN"
    exit 1
fi

if [ ! -f "$PLIST_SRC" ]; then
    echo "Error: com.darwinite.guest.plist not found at: $PLIST_SRC"
    exit 1
fi

echo "Installing darwinited to /usr/local/bin/darwinited (may prompt for macOS password)..."
sudo mkdir -p /usr/local/bin
sudo cp "$DAEMON_BIN" /usr/local/bin/darwinited
sudo chmod +x /usr/local/bin/darwinited

echo "Installing LaunchAgent to $PLIST_DST..."
mkdir -p "$HOME/Library/LaunchAgents"
cp "$PLIST_SRC" "$PLIST_DST"

echo "Starting com.darwinite.guest service..."
launchctl bootout "gui/$GUI_UID/com.darwinite.guest" 2>/dev/null || true
launchctl bootstrap "gui/$GUI_UID" "$PLIST_DST"

echo ""
echo "============================================================"
echo "darwinited is now installed and active!"
echo ""
echo "IMPORTANT: To use 'darwinite menu' and 'darwinite click-menu',"
echo "grant Accessibility permission to /usr/local/bin/darwinited in:"
echo "  System Settings -> Privacy & Security -> Accessibility"
echo "(Open System Settings from WSM 0.2.4's System Apps folder.)"
echo "============================================================"
