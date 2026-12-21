#!/bin/sh
set -eu
sed -e "s|\${S3_ACCESS_KEY_ID}|${S3_ACCESS_KEY_ID}|" \
	-e "s|\${S3_SECRET_ACCESS_KEY}|${S3_SECRET_ACCESS_KEY}|" \
	/etc/seaweedfs/s3.json >/tmp/s3.json
exec /entrypoint.sh "$@"
