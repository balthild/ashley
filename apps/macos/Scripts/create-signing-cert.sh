#!/bin/sh
#
# Create the self-signed certificate Ashley is signed with.
#
#   apps/macos/Scripts/create-signing-cert.sh [output-directory]
#
# Default output directory: apps/macos/build/signing
#
# Writes <output>/Ashley-Signing.p12 (certificate and private key, ready to
# import) and prints the password protecting it.
#
# The certificate is valid for 100 years on purpose. macOS pins TCC grants to
# the signing certificate, so what forces users to re-authorise is replacing
# the certificate, not it expiring. Keep this one.
#
# Whoever holds the .p12 can sign software macOS treats as this app, so move it
# into 1Password and delete the local copy.
set -eu

name=Ashley-Signing
out_dir=${1:-apps/macos/build/signing}
password=$(openssl rand -hex 24)

mkdir -p "$out_dir"
p12="$out_dir/$name.p12"

work=$(mktemp -d "${TMPDIR:-/tmp}/ashley-cert.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM

# LibreSSL 3.3.6 (shipped by macOS) supports -addext. The code-signing EKU is
# required for codesign to treat the certificate as a signing identity.
openssl req -x509 -newkey rsa:2048 -nodes -days 36500 \
	-keyout "$work/key.pem" -out "$work/cert.pem" \
	-subj "/CN=$name/O=Ashley" \
	-addext "keyUsage=critical,digitalSignature" \
	-addext "extendedKeyUsage=critical,codeSigning" \
	-addext "basicConstraints=critical,CA:false" 2>/dev/null

openssl pkcs12 -export -out "$p12" \
	-inkey "$work/key.pem" -in "$work/cert.pem" \
	-name "$name" -passout "pass:$password"

fingerprint=$(openssl x509 -in "$work/cert.pem" -noout -fingerprint -sha1 | cut -d= -f2)

printf '\n'
printf '%s\n' "Created $p12"
printf '%s\n' "  password:  $password"
printf '%s\n' "  SHA-1:     $fingerprint"
printf '\n'
printf '%s\n' "Next:"
printf '%s\n' "  1. In 1Password, add an item named \"Ashley-Signing\"."
printf '%s\n' "  2. Add a text field labelled \"p12\" and paste the certificate into it:"
printf '%s\n' "       openssl base64 -A -in '$p12' | pbcopy"
printf '%s\n' "  3. Set the item's own password field to the password above."
printf '%s\n' "  4. Delete the local copy:"
printf '%s\n' "       rm -rf '$out_dir'"
