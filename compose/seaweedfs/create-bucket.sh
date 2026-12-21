#!/bin/sh
set -eu
shell() {
	echo "$1" | weed shell -master=seaweedfs:9333 -filer=seaweedfs:8888
}
if shell s3.bucket.list | grep -qw "$BUCKET"; then
	exit 0
fi
shell "s3.bucket.create -name $BUCKET"
