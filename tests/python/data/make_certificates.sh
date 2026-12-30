#!/bin/sh
# Makes the certificates of the tests of https:// (test_repository.py) in the directory of this file:
#
#   authority.pem   a certificate authority; its key is thrown away
#   localhost.pem   for localhost and 127.0.0.1, valid until 2100
#   other-name.pem  for another name
#   expired.pem     for localhost, but expired in 2021
#   client.pem      for a client, signed by itself
#   test-only.key   the key of the four certificates
#
# The key is public, and only for these tests: never trust the authority or use the key anywhere else.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

cat > ca.cnf <<'END'
[ca]
default_ca = tests
[tests]
database = index.txt
new_certs_dir = .
rand_serial = yes
default_md = sha256
policy = names
unique_subject = no
[names]
commonName = supplied
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = serverAuth
subjectKeyIdentifier = hash
authorityKeyIdentifier = keyid
subjectAltName = $ENV::NAMES
[client]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature
extendedKeyUsage = clientAuth
[req]
distinguished_name = empty
[empty]
END
: > index.txt
export NAMES=DNS:unused

new_key() {
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out "$1"
}

# make OUTPUT SUBJECT KEY SECTION FROM UNTIL [-selfsign]
make() {
    openssl req -new -config ca.cnf -key "$3" -subj "/CN=$2" -out request.pem
    openssl ca -batch -notext -config ca.cnf -extensions "$4" -startdate "$5" -enddate "$6" ${7:-} \
        -keyfile authority.key ${7:--cert authority.pem} -in request.pem -out made.pem
    { echo "For the tests of chronograph only (see make_certificates.sh)."; cat made.pem; } > "$1"
}

new_key authority.key
new_key server.key
make authority.pem "Chronograph tests" authority.key authority 20200101000000Z 21000101000000Z -selfsign
NAMES=DNS:localhost,IP:127.0.0.1 make localhost.pem localhost server.key server 20200101000000Z 21000101000000Z
NAMES=DNS:elsewhere.example make other-name.pem elsewhere.example server.key server 20200101000000Z 21000101000000Z
NAMES=DNS:localhost,IP:127.0.0.1 make expired.pem localhost server.key server 20200101000000Z 20210101000000Z
openssl req -new -x509 -config ca.cnf -extensions client -key server.key -subj "/CN=client" -days 27000 -out made.pem
{ echo "For the tests of chronograph only (see make_certificates.sh)."; cat made.pem; } > client.pem
{ echo "A public key pair for the tests of chronograph only (see make_certificates.sh)."; cat server.key; } > test-only.key
cp authority.pem localhost.pem other-name.pem expired.pem client.pem test-only.key "$here"
