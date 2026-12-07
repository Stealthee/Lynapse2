#!/bin/sh
# sudo tools/install-hidraw-rule.sh: give the logged-in user access to the Razer settings interfaces (no replug needed)
set -e
cd "$(dirname "$0")/.."
install -m644 packaging/70-blackshark-v3pro-hidraw.rules /etc/udev/rules.d/
udevadm control --reload
udevadm trigger --subsystem-match=hidraw
udevadm settle
echo "Razer hidraw rule installed."
