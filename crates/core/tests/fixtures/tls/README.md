These DER files are public, throwaway localhost TLS test fixtures. The private
key is intentionally included for the local mock server; it is not a credential
for any real service. `localhost.der` is a self-signed leaf with only the
`localhost` DNS SAN. `expired.der` uses the same key but expired in January 2001.
Tests trust only their chosen fixture certificate and never disable validation.
