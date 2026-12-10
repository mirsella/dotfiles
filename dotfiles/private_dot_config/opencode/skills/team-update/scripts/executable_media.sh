#!/usr/bin/env bash
# Compress media for a report. Usage: media.sh RUN_DIR FILE...
# Images become WebP (at most 900 px wide). Videos become H.264 MP4 with no audio and faststart
# (at most 900 px wide when portrait, 1280 px when landscape).
# Writes RUN_DIR/out/m/<stem>.<sha10>.<ext>; reference each one in the page as m/<stem>.<ext>.
set -euo pipefail
(($# >= 2)) || { echo 'usage: media.sh RUN_DIR FILE...' >&2; exit 2; }
dst=$(realpath -m "$1")/out/m
shift
mkdir -p "$dst"
for src in "$@"; do
	name=${src##*/} stem=${name%.*}
	if [[ ${name,,} =~ \.(mp4|mov|webm|mkv)$ ]]; then
		ext=mp4 args=(-an -vf "scale='if(gt(iw,ih),min(1280,iw),min(900,iw))':-2" -c:v libx264 -crf 27 -preset slow -pix_fmt yuv420p -movflags +faststart)
	else
		ext=webp args=(-vf "scale='min(900,iw)':-2" -c:v libwebp -quality 82)
	fi
	find "$dst" -maxdepth 1 -name "$stem.*" -delete
	tmp=$dst/.$stem.tmp.$ext
	ffmpeg -y -v error -i "$src" "${args[@]}" "$tmp"
	out=$stem.$(sha256sum "$tmp" | cut -c1-10).$ext
	mv "$tmp" "$dst/$out"
	echo "m/$stem.$ext -> $out $(stat -c %s "$dst/$out")"
done
