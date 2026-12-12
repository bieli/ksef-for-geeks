# Changelog

All notable changes to this project are documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.2] - 2026-12-12

Documentation only; the application is the same as in 1.0.1.

### Added
- Polish documentation in `README.pl.md`.
- README: the `cargo install` command and badges.

## [1.0.1] - 2026-12-12

Initial release: a terminal client for KSeF 2.0, built on [`ksef-rs`](https://crates.io/crates/ksef-rs) 1.0 and Ratatui.
Tested end to end against the KSeF TEST environment.

### Added
- Invoices received, issued, as a third party and as an authorised entity: search in KSeF, local filter, sorting and CSV export.
- Readable view of FA(2) and FA(3) invoices, the source XML, hash check against KSeF and the KOD I verification QR code.
- Local archive of everything downloaded, with an incremental sync based on encrypted bulk exports.
- Sending of invoice files or whole directories in online and batch sessions, with the result and rejection reason per invoice.
- Sending history with the status of every invoice and UPO receipts.
- KSeF tokens: list, generate and revoke.
- Permissions: own, granted and received; granting to a person or a company, and revoking.
- Account view with API limits and active logins.
- Features follow the permissions in the access token; tabs without access say which permission is missing.
- Login with a KSeF token or a certificate (XAdES), and profiles that read the token from an environment variable or a command.
- `--sandbox`: a random company with fictitious invoices on the KSeF TEST environment, no account needed.

### Security
- Sending on PRODUCTION requires typing the NIP. Files whose result is unknown, or which KSeF has accepted, are not sent again.
- Tokens are never written to disk or to the log, and quitting ends the KSeF session.
- Archive files are readable only by their owner (Unix).
- Invoice text is stripped of terminal escapes and bidirectional overrides, and formulas are escaped in CSV.

### Known limitations
- Schemas other than FA(2) and FA(3) open as XML only, and invoices cannot be created in the app.
- Grants for subunits and EU entities, indirect grants, and approving tokens generated in a token session are not supported.
