#!/usr/bin/env bash
# For CI only. Ubuntu from 26.04 on has an AppArmor profile that keeps
# mosquitto to its own directories, so it cannot read the configuration the
# harness gives each private broker, nor write that broker's log. Allow it
# the harness's directories and nothing else.
set -euo pipefail
profile=/etc/apparmor.d/mosquitto
[ -e "$profile" ] || { echo "no AppArmor profile for mosquitto: nothing to allow"; exit 0; }
echo 'file /tmp/oracle-*/** rw,' | sudo tee -a /etc/apparmor.d/local/mosquitto
sudo apparmor_parser --replace "$profile"
