# Changelog

All notable changes to this project are documented in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Terminal client for KSeF 2.0 built on `ksef-rs`, with features enabled according to the permissions in the access token.
- Invoices: search in KSeF, local filter, readable view of FA(2) and FA(3), XML, hash check, QR verification code, CSV export, and incremental bulk sync to a local archive.
- Sending of invoice files in online and batch sessions, with the rejection reason per invoice.
- Sending history with UPO receipts, KSeF tokens, permissions, API limits and active logins.
- Profiles that read the token from an environment variable or a command, or log in with a certificate.
- `--sandbox`: a random company with sample invoices on the KSeF TEST environment.
