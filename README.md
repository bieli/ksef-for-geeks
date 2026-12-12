# KSeF For Geeks

[![crates.io](https://img.shields.io/crates/v/ksef-for-geeks.svg)](https://crates.io/crates/ksef-for-geeks)
[![docs.rs](https://docs.rs/ksef-for-geeks/badge.svg)](https://docs.rs/ksef-for-geeks)
[![CI](https://github.com/bieli/ksef-for-geeks/actions/workflows/ci.yml/badge.svg)](https://github.com/bieli/ksef-for-geeks/actions/workflows/ci.yml)
[![Live tests](https://github.com/bieli/ksef-for-geeks/actions/workflows/live-tests.yml/badge.svg)](https://github.com/bieli/ksef-for-geeks/actions/workflows/live-tests.yml)
![MSRV](https://img.shields.io/badge/MSRV-1.89-blue)
![License](https://img.shields.io/crates/l/ksef-for-geeks.svg)

**🇵🇱 [Polska wersja dokumentacji → README.pl.md](README.pl.md)**

A terminal client for **KSeF 2.0**, the Polish National e-Invoice System
(*Krajowy System e-Faktur*). Receive, read, archive and send invoices, and
manage tokens and permissions, without leaving the keyboard.

Built with [`ksef-rs`](https://crates.io/crates/ksef-rs) and
[Ratatui](https://ratatui.rs).

![List of received invoices: seller, number, type and gross amount, with a dot next to those not downloaded yet](docs/screenshots/invoices.png)

> Independent open-source project, not affiliated with the Polish Ministry of
> Finance. Try it on TEST before you point it at production.

## Install

With [Rust](https://rustup.rs) 1.89 or newer:

```bash
cargo install ksef-for-geeks --locked
```

## Try it now

No account, token or certificate needed:

```bash
ksef-for-geeks --sandbox
```

This creates a random company in the public KSeF **TEST** environment, logs in
with a self-signed seal and sends itself a few fictitious invoices.

From a clone of this repository, use `cargo run --release -- --sandbox`.

## What it does

| Tab | Features | Permission |
|-----|----------|------------|
| **Invoices** | Received, issued, third party and authorised. Search in KSeF, local filter, readable view and XML, hash check against KSeF, QR verification code, save XML, CSV, incremental bulk sync | `InvoiceRead` |
| **Send** | A file or a directory of FA XML, online or batch session, offline mode, result and rejection reason per invoice | `InvoiceWrite` |
| **Sessions** | Sending history, status of every invoice, UPO receipts | `Introspection` or `InvoiceWrite` |
| **Tokens** | List, generate, revoke KSeF tokens | |
| **Permissions** | Mine, granted by us, granted to us. Grant to a person or a company, revoke | `CredentialsRead` / `CredentialsManage` |
| **Account** | Session, API limits, active logins | |
| **Log** | What happened in this run | |

The app reads the permissions of your session from its access token. Tabs you
have no access to are crossed out and say what is missing.

Press `?` for all keys.

## Screenshots

All taken in sandbox mode on KSeF TEST, with fictitious companies and invoices.

**Read an invoice**, checked against the hash in KSeF:

![Readable view of an FA(3) invoice with seller, buyer, items, VAT and payment details](docs/screenshots/reader.png)

**Verify it in KSeF** by scanning the QR code:

![QR code with the KSeF verification link on top of the invoice](docs/screenshots/qr.png)

**Send a directory of invoices** and see why KSeF rejected one:

![Result of sending: accepted invoices with KSeF numbers and one rejected because of a wrong seller NIP](docs/screenshots/send.png)

**Grant permissions**, for example to an accounting office:

![Form that grants InvoiceRead and InvoiceWrite to a company](docs/screenshots/permissions.png)

## Logging in

From the menu, with a **KSeF token** or a **certificate** (XAdES: PEM
certificate and unencrypted PKCS#8 key, see the
[`ksef-rs` README](https://github.com/bieli/ksef-rs#with-a-xades-signature-certificate)
for converting a `.p12`). Or without the menu:

```bash
KSEF_TOKEN=... ksef-for-geeks --env prod --nip 5265877635
ksef-for-geeks --profile acme
```

Profiles live in `~/.config/ksef-for-geeks/config.toml`. They say where the
token *is*, never what it is:

```toml
download_dir = "~/Documents/ksef"   # default: the download directory

[[profile]]
name = "acme"
env = "prod"                        # test, demo, prod
context = "5265877635"              # NIP, NIP-XXXXX (internal id) or NIP-VAT UE
token_command = "pass show ksef/acme"

[[profile]]
name = "acme-ci"
env = "test"
context = "5265877635"
token_env = "ACME_KSEF_TOKEN"

[[profile]]
name = "seal"
env = "demo"
context = "5265877635"
cert = "~/keys/cert.pem"
key = "~/keys/key.pem"
```

A profile without any of these asks for the token. `token_command` runs in the
background, so a password manager has to ask for its passphrase in a window,
not in the terminal.

## The local archive

KSeF allows only about 20 searches, 20 exports and 64 downloads per hour, and
accepted invoices never change. So everything fetched once is kept in
`~/.local/share/ksef-for-geeks/<environment>/<context>/` (readable only by you)
and stays on screen when a search fails or the hourly limit is used up.

**Sync** (`S`) is the way to get everything: it uses encrypted bulk exports, one
request per up to 10 000 invoices, and continues from the last checkpoint.
The checkpoint moves only up to the date for which KSeF guarantees
completeness, so invoices that are still being stored are not skipped.

## Safety

* On PRODUCTION you have to type your NIP before sending: accepted invoices are
  legally binding.
* If the connection breaks while sending, the result is shown as *unknown* and
  the file is not offered again: check the Sessions tab first. Invoices already
  accepted are not sent twice, even after reloading the directory.
* Tokens are never written to disk or to the log. Quitting ends the KSeF session.
* Text from invoices is stripped of terminal escapes and bidirectional
  overrides. CSV cells that a spreadsheet would run as a formula are escaped.

## Limitations

* The readable view covers FA(2)/FA(3). Other schemas (PEF, FA_RR) open as XML.
* It sends the XML you have; it does not create invoices.
* Grants for subunits, EU entities and indirect grants are not supported, nor is
  approving tokens that were generated in a token session.
* Copying uses `wl-copy`, `xclip`, `xsel` or `pbcopy`, otherwise the terminal
  itself (OSC 52), which not every terminal supports.

## Development

```bash
cargo test                                                  # offline
cargo test --test live_sandbox -- --ignored --nocapture     # real KSeF TEST, no secrets
```

The UI is a state machine without I/O (`app`: keys and events in, commands out),
`ui` draws it, and `backend` is the only module that talks to KSeF.

### Releasing

1. Move the `Unreleased` entries in `CHANGELOG.md` to a new `## [X.Y.Z] - date` section and set `version` in `Cargo.toml` (and `Cargo.lock`).
2. Get the commit onto `main`, then `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. The `Release` workflow checks the tag, the changelog, fmt, clippy and tests, then publishes to crates.io and creates the GitHub release.

Credentials for crates.io are described at the top of `.github/workflows/release.yml`.

## License

Apache-2.0
