#!/usr/bin/env bash
# The signer in ci.yml binds the tag, archive name and digest to one statement.
set -euo pipefail
archive=soli-linux-amd64.tar.gz
tag="v${SOLI_VERSION:?}"
dir=${1:?expected staging directory}
digest=$(sha256sum "$dir/$archive" | cut -d' ' -f1)
if [[ -z ${SOLI_RELEASE_PUBKEY:-} ]]; then
  # Historical releases require an independently approved, version-bound pin.
  if [[ ${SOLI_WWW_ARCHIVE_PIN:-} != "$tag:$digest" ]]; then
    echo 'Missing or mismatched SOLI_WWW_ARCHIVE_PIN (vVERSION:sha256)' >&2
    exit 1
  fi
  exit 0
fi

# Convert the base64 uncompressed P-256 point to SubjectPublicKeyInfo, as install.sh does.
{
  printf '\060\131\060\023\006\007\052\206\110\316\075\002\001\006\010\052\206\110\316\075\003\001\007\003\102\000'
  printf '%s' "$SOLI_RELEASE_PUBKEY" | tr -d '[:space:]' | base64 --decode
} > "$dir/key.der"
[[ $(wc -c < "$dir/key.der") == 91 ]]
base64 --decode < "$dir/$archive.sig" > "$dir/signature.der"
printf '%s\n%s\n%s\n' "$tag" "$archive" "$digest" > "$dir/statement"
openssl dgst -sha256 -verify "$dir/key.der" -keyform DER \
  -signature "$dir/signature.der" "$dir/statement"
