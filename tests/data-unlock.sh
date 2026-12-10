#!/usr/bin/env bash
# Check the evaluated data crypttab with systemd's real generator.
# usage: data-unlock.sh SYSTEMD CRYPTTAB
set -euo pipefail
systemd=$1 crypttab=$2
output=$(mktemp -d)
trap 'rm -rf "$output"' EXIT
failures=0
fail() {
	echo "FAIL: $*" >&2
	failures=$((failures + 1))
}

SYSTEMD_CRYPTTAB=$crypttab SYSTEMD_IN_INITRD=0 SYSTEMD_PROC_CMDLINE= \
	"$systemd/lib/systemd/system-generators/systemd-cryptsetup-generator" "$output" "$output" "$output"

names=$(awk 'NF { print $1 }' "$crypttab" | paste -sd' ')
expected="backup1-crypt backup3-crypt backup4-crypt fast-crypt tank1-crypt tank2-crypt tank3-crypt tank4-crypt"
[[ $names == "$expected" ]] || fail "volumes: $names"

while read -r name device keyfile flags; do
	[[ -n $name ]] || continue
	unit=$("$systemd/bin/systemd-escape" --template=systemd-cryptsetup@.service "$name")
	contents=$(<"$output/$unit")
	[[ -L $output/cryptsetup.target.wants/$unit ]] || fail "$name is not wanted by cryptsetup.target"
	[[ ! -e $output/cryptsetup.target.requires/$unit ]] || fail "$name is required by cryptsetup.target"
	[[ $contents != *"Before=cryptsetup.target"* ]] || fail "$name orders before cryptsetup.target"
	[[ $keyfile == - ]] || fail "$name has keyfile $keyfile"
	[[ $flags == *x-systemd.device-timeout=30s* ]] || fail "$name lacks the device timeout"
	wanted=(headless=true "$device" tpm2-device=auto tpm2-pcrs=7 password-cache=no
		tpm2-signature=/run/credentials/@encrypted/predator-pcr-signature)
	[[ $name != fast-crypt ]] || wanted+=(discard)
	for text in "${wanted[@]}"; do
		[[ $contents == *"$text"* ]] || fail "$name lacks $text"
	done
done <"$crypttab"

((failures == 0))
