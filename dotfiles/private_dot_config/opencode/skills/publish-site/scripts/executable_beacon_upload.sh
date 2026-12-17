#!/usr/bin/env bash
# Publish a folder to an owned Beacon site with the three-call flow.
# usage: beacon_upload.sh DIR SLUG
# Needs BEACON_API_KEY. Creates the site, or a new version when the slug exists.
set -euo pipefail

root=${1:?usage: beacon_upload.sh DIR SLUG}
slug=${2:?usage: beacon_upload.sh DIR SLUG}
api=https://beacon.host
: "${BEACON_API_KEY:?BEACON_API_KEY is not set}"

content_type() {
	case "${1,,}" in
	*.html | *.htm) echo text/html ;;
	*.css) echo text/css ;;
	*.js | *.mjs) echo text/javascript ;;
	*.json | *.map) echo application/json ;;
	*.txt | *.md) echo text/plain ;;
	*.csv) echo text/csv ;;
	*.xml) echo application/xml ;;
	*.svg) echo image/svg+xml ;;
	*.png) echo image/png ;;
	*.jpg | *.jpeg) echo image/jpeg ;;
	*.gif) echo image/gif ;;
	*.webp) echo image/webp ;;
	*.avif) echo image/avif ;;
	*.ico) echo image/vnd.microsoft.icon ;;
	*.mp4) echo video/mp4 ;;
	*.webm) echo video/webm ;;
	*.mp3) echo audio/mpeg ;;
	*.wav) echo audio/wav ;;
	*.ogg) echo audio/ogg ;;
	*.pdf) echo application/pdf ;;
	*.wasm) echo application/wasm ;;
	*.woff) echo font/woff ;;
	*.woff2) echo font/woff2 ;;
	*.ttf) echo font/ttf ;;
	*.zip) echo application/zip ;;
	*) echo application/octet-stream ;;
	esac
}

# Print the body, then the status code on its own last line. The request body,
# if any, comes from stdin: a large manifest would overflow an argument.
call() {
	curl -sS -X "$1" "$api$2" \
		-H "Authorization: Bearer $BEACON_API_KEY" \
		-H "X-Beacon-Client: claude-code" \
		-H "Content-Type: application/json" \
		${3:+--data-binary @-} -w '\n%{http_code}'
}

files=$(mktemp)
trap 'rm -f "$files"' EXIT
(cd "$root" && find . -type f -printf '%P\n' | LC_ALL=C sort | while IFS= read -r path; do
	jq -n --arg path "$path" --argjson size "$(stat -c %s -- "$path")" \
		--arg type "$(content_type "$path")" \
		--arg hash "sha256:$(sha256sum -- "$path" | cut -d' ' -f1)" \
		'{path: $path, size: $size, contentType: $type, hash: $hash}'
done | jq -s .) >"$files"

response=$(jq --arg slug "$slug" '{slug: $slug, files: .}' "$files" | call POST /v1/sites body)
if [[ ${response##*$'\n'} == 409 ]]; then
	response=$(jq '{files: .}' "$files" | call POST "/v1/sites/$slug/versions" body)
fi
status=${response##*$'\n'} site=${response%$'\n'*}
[[ $status == 200 || $status == 201 ]] || {
	echo "create failed: $status $site" >&2
	exit 1
}

jq -r '"\(.uploads.pending | length) to upload, \(.uploads.skipped | length) skipped"' <<<"$site"
jq -r '.uploads.pending[] | [.path, .uploadUrl] | @tsv' <<<"$site" | while IFS=$'\t' read -r path url; do
	curl --fail-with-body -sS -X PUT "$url" -H "Content-Type: $(content_type "$path")" \
		--data-binary "@$root/$path" -o /dev/null
	echo "uploaded $path"
done

response=$(call POST "$(jq -r .version.finalizeUrl <<<"$site")")
status=${response##*$'\n'}
[[ $status == 200 || $status == 201 ]] || {
	echo "finalize failed: $status ${response%$'\n'*}" >&2
	exit 1
}
jq -cn --arg url "https://$slug.beacon.host" --arg version "$(jq -r .version.id <<<"$site")" \
	'{url: $url, version: $version}'
