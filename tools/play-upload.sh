#!/usr/bin/env bash
# The first Play release is manual. Subsequent runs can only update GameLink
# on the internal testing track. Called after verifying and saving the AAB.
set -euo pipefail

if [[ -z ${PLAY_SERVICE_ACCOUNT_JSON:-} ]]; then
    echo "::notice::PLAY_SERVICE_ACCOUNT_JSON is unset in android-beta. Keeping the signed artifact without uploading to Google Play."
    exit 0
fi
[[ $# == 1 && -s $1 ]] || { echo 'Expected one signed AAB' >&2; exit 2; }
bundle=$1
package=com.ensignenterprises.gamelink
api=https://androidpublisher.googleapis.com/androidpublisher/v3/applications/$package
upload=https://androidpublisher.googleapis.com/upload/androidpublisher/v3/applications/$package
oauth=https://oauth2.googleapis.com/token

# Keep credentials out of command arguments, child environments and logs.
export -n PLAY_SERVICE_ACCOUNT_JSON
umask 077
work=$(mktemp -d)
edit=
cleanup() {
    if [[ -n $edit ]]; then
        curl -q -fsS --max-time 15 -X DELETE -H @"$work/auth" "$api/edits/$edit" >/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
base64url() { openssl base64 -A | tr '+/' '-_' | tr -d '='; }

# OAuth service account flow. Only use Google's fixed endpoints.
jq -er '.private_key | strings | select(length > 0)' <<<"$PLAY_SERVICE_ACCOUNT_JSON" > "$work/key"
email=$(jq -er '.client_email | strings | select(length > 0)' <<<"$PLAY_SERVICE_ACCOUNT_JSON")
unset PLAY_SERVICE_ACCOUNT_JSON
header=$(printf '%s' '{"alg":"RS256","typ":"JWT"}' | base64url)
claims=$(jq -nc --arg iss "$email" --arg aud "$oauth" --argjson now "$(date +%s)" \
    '{iss:$iss,aud:$aud,scope:"https://www.googleapis.com/auth/androidpublisher",iat:$now,exp:($now+600)}' | base64url)
sig=$(printf '%s.%s' "$header" "$claims" | openssl dgst -sha256 -sign "$work/key" -binary | base64url)
unlink "$work/key"
printf '%s.%s.%s' "$header" "$claims" "$sig" > "$work/assertion"
token=$(curl -q -fsS --max-time 60 --retry 3 "$oauth" \
    --data-urlencode grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer \
    --data-urlencode "assertion@$work/assertion" | jq -er '.access_token | strings | select(length > 0)')
printf 'Authorization: Bearer %s\n' "$token" > "$work/auth"
unset token
unlink "$work/assertion"

play() { curl -q -fsS --max-time 900 -H @"$work/auth" "$@"; }
edit=$(play -X POST -H 'Content-Type: application/json' --data '{}' "$api/edits" |
    jq -er '.id | strings | select(test("^[A-Za-z0-9_-]+$"))')
code=$(play -X POST -H 'Content-Type: application/octet-stream' --data-binary @"$bundle" \
    "$upload/edits/$edit/bundles?uploadType=media" | jq -er '.versionCode | numbers | select(. > 0)')
release=$(jq -nc --arg code "$code" \
    '{track:"internal",releases:[{versionCodes:[$code],status:"completed"}]}')
play -X PUT -H 'Content-Type: application/json' --data "$release" "$api/edits/$edit/tracks/internal" >/dev/null
play -X POST --data '' "$api/edits/$edit:commit" >/dev/null
edit=
echo "Released $package versionCode $code to Play internal testing."
