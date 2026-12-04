#!/bin/sh
# Runs inside the rclone container (docs/storage.md): mounts the bucket on /mnt/storage, a folder
# inside /mnt, which the host shares with this container (rshared) and with artcraftCloud
# (rslave). Mounting in a subfolder rather than on /mnt itself is what lets this script clean up
# after a crash. The bucket and its keys come from the environment (RCLONE_CONFIG_S3_*).
set -eu
: "${ARTCRAFT_S3_BUCKET:?ARTCRAFT_S3_BUCKET is not set}"
dir=/mnt/storage
# A mount rclone left behind when it was killed (the newest one on the folder, and a FUSE one)
# makes every access fail with "Transport endpoint is not connected". Detach it; as the mount is
# below /mnt, which is shared, that detaches it on the host and for artcraftCloud too.
if awk -v d="$dir" '$5 == d { line = $0 } END { exit !(line ~ / - fuse/) }' /proc/self/mountinfo; then
  echo "Detaching a stale mount on $dir"
  fusermount3 -uz "$dir" || true
fi
mkdir -p "$dir"
# rclone's remote control, on this container's loopback only and behind a password nobody keeps:
# the stop handler below asks it whether uploads are still waiting.
rc_url=http://127.0.0.1:5572
rc_user=artcraft
rc_pass=$(head -c 24 /dev/urandom | base64 | tr -dc 'A-Za-z0-9')
# --vfs-cache-mode full: files are written and read through a cache on the host's disk, so
# renames, WebDAV and zip downloads see an ordinary file system. --s3-directory-markers keeps
# empty folders. --use-server-modtime avoids one request per file when listing a folder.
rclone mount "s3:${ARTCRAFT_S3_BUCKET}${ARTCRAFT_S3_PREFIX:+/${ARTCRAFT_S3_PREFIX#/}}" "$dir" \
  --allow-other --uid 10001 --gid 10001 --umask 077 \
  --vfs-cache-mode full --cache-dir /cache \
  --vfs-cache-max-size "${ARTCRAFT_S3_CACHE_SIZE:-5G}" --vfs-cache-min-free-space 1G --vfs-cache-max-age 24h \
  --vfs-write-back 5s --dir-cache-time 5m \
  --s3-directory-markers --use-server-modtime --s3-no-check-bucket \
  --buffer-size 8M --transfers 4 --log-level NOTICE \
  --rc --rc-addr 127.0.0.1:5572 --rc-user "$rc_user" --rc-pass "$rc_pass" &
pid=$!

# On a stop, rclone alone would unmount at once and leave files it has not uploaded yet in its
# cache until the next start. Wait (up to 110 s, inside the 2 minute stop grace period) until the
# upload queue is empty, then stop it.
stop=0
trap 'stop=1' TERM INT
status=0
wait "$pid" || status=$?
if [ "$stop" = 1 ]; then
  waited=0
  while [ "$waited" -lt 110 ]; do
    queue=$(rclone rc vfs/queue --url "$rc_url" --user "$rc_user" --pass "$rc_pass" 2> /dev/null | tr -d ' \n') || queue=
    case "$queue" in *'"queue":[]'*) break ;; esac
    [ -n "$queue" ] && echo "Waiting for uploads to finish before unmounting..."
    waited=$((waited + 2))
    sleep 2
  done
  kill -TERM "$pid" 2> /dev/null || true
  wait "$pid" 2> /dev/null || true
  status=0
fi
exit "$status"
