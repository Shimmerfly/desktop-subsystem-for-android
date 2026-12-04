#!/usr/bin/env bash
# Signs an image folder's image.json with the image's verified boot key (avb.pem in the key set
# from make-keys.sh) as image.json.sig: PKCS #1 v1.5 with SHA-256. The host is the guest's
# bootloader and checks it with DSA's AVB public key before every boot, so the kernel, initrd and
# system disk hashes and the kernel command line image.json records are as trusted as the vbmeta
# images, which the same key signs. make-image.py signs what it makes; run this again after
# anything changes image.json (dsa-release direct-mapped records the system disk's hashes in it).
#
#   dsa/guest/image/sign-image.sh <image-dir> <keys>
set -euo pipefail
dir="${1:?usage: sign-image.sh <image-dir> <keys>}"
keys="${2:?usage: sign-image.sh <image-dir> <keys>}"
key="$keys/avb.pem"
[[ -f "$key" ]] || { echo "the key set in $keys has no avb.pem" >&2; exit 1; }
[[ -f "$dir/image.json" ]] || { echo "$dir has no image.json" >&2; exit 1; }
openssl dgst -sha256 -sign "$key" -out "$dir/image.json.sig" "$dir/image.json"
openssl dgst -sha256 -prverify "$key" -signature "$dir/image.json.sig" "$dir/image.json" > /dev/null
echo "signed $dir/image.json"
