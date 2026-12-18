# vault

An encrypted file vault: named entries in one file, sealed under a key
derived from a password, the whole file signed.

It shows `core::crypto`:

- `argon2::derive` (Argon2id, `Params::recommended()`: 64 MiB, 3 passes)
  stretching the password with a random salt kept in the header, then
  `hkdf::extract` / `expand` splitting the result into one key per use;
- `Aead` (ChaCha20-Poly1305) sealing each entry with a fresh random
  nonce from `std::random::bytes`, and the header plus the entry name as
  associated data, so an entry moved to another name does not open;
- `ed25519::SigningKey` signing the file on every write, and
  `VerifyingKey::verify` checking it with the public key in the header,
  with no password (`vault verify`);
- `Secret` for the password and keys (wiped when released) and
  `constant_time_eq` for the password check, a keyed `Blake2b` of the
  header;
- `std::terminal::raw_mode` reading a password with echo off.

A wrong password and a modified file are told apart: the signature is
checked first (`the vault file was modified ...`), then the password
(`wrong password`).

## File format

Integers little-endian:

```text
magic "NABIVLT1" | memory_kib: u32 | iterations: u32 | lanes: u32
| salt: 16 | public key: 32 | verifier: 32 | count: u32
| count * (name_len: u16 | name | nonce: 12 | len: u32 | sealed)
| signature: 64
```

`sealed` is the ciphertext and its 16-byte tag. The signature covers
every byte before it. The file is replaced atomically on each write
(`std::fs::write_atomic`).

## Run

```sh
nabi build --release
export VAULT_PASSWORD='correct horse'
./target/release/vault init
./target/release/vault put notes README.md
./target/release/vault list
./target/release/vault get notes
./target/release/vault rm notes
./target/release/vault verify
```

The vault is `secrets.vault`, or `--vault <file>` (or `$VAULT_FILE`).
The password is the first line of `--password-file <file>`, else
`$VAULT_PASSWORD`, else typed on the terminal with echo off (twice for
`init`). Exit status: 0 on success, 1 on an error, 2 on a usage error.

`nabi test` builds vaults with cheap Argon2 costs under the temp
directory and checks a round trip, a wrong password, flipped bits in an
entry and in the header, and a truncated file.

An example, not a product: `core::crypto` is tested against NIST and
Wycheproof vectors but not independently audited.
