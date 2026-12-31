# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in **Freewill** (especially around the Remote access gate, authentication, local execution approvals, or Telegram integration), please report it privately using [GitHub Private Vulnerability Reporting](https://github.com/nokalabs/freewill/security/advisories/new) rather than opening a public issue.

We aim to acknowledge reports within 48 hours and publish a fix promptly.

## Automated Scanning

This repository runs automated security checks on every push, pull request, and weekly schedule:

- **GitHub CodeQL** (`rust`, `javascript-typescript`, `actions`)
- **`lite-audit`** (AST, secret, privacy, and supply-chain scanner uploading SARIF to Code Scanning)
- **RustSec (`cargo-audit`)** and **Dependabot** (`cargo`, `npm`, `github-actions`)
