# SAML test fixtures

Two throwaway RSA-2048 key pairs with self-signed certificates, for
`src/interpreter/builtins/saml.rs` and `tests/saml_generator_test.rs`: `idp` is
the identity provider the tests trust, `other` signs the forgeries. They
protect nothing — never configure either certificate in an application.

    openssl req -x509 -newkey rsa:2048 -nodes -keyout idp.key -out idp.crt \
      -days 36500 -subj "/CN=Test IdP idp"

`weak.crt` is an RSA-1024 certificate (its key was not kept), for the test
that refuses a signing key under 2048 bits:

    openssl req -x509 -newkey rsa:1024 -nodes -keyout /dev/null -out weak.crt \
      -days 36500 -subj "/CN=weak-idp.test"

`sp` is the application's own pair: what an identity provider encrypts for, and
what signs the application's logout messages. `sp_2047.key` is a key one bit
short of the 2048 required:

    openssl req -x509 -newkey rsa:2048 -nodes -keyout sp.key -out sp.crt \
      -days 36500 -subj "/CN=Test SP"
    openssl genrsa -out sp_2047.key 2047

`xmlsec_<content>_<key transport>.xml` are responses this repository did not
write: signed with `idp.key`, then encrypted for `sp.crt`, by xmlsec1 1.3.13,
which also decrypted each of them back. They are what says our reading of XML
Encryption is the one others have, not only the reverse of our own writing.
`../xmlenc/vectors.json` does the same for the two layers below, RSA-OAEP and
AES, with OpenSSL.
