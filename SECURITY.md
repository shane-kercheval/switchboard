# Security policy

## Report a vulnerability

Report a vulnerability privately through GitHub, with [the vulnerability report form](https://github.com/shane-kercheval/switchboard/security/advisories/new). GitHub keeps the report private until the maintainer publishes it. Don't open a public issue for a vulnerability.

Include enough for someone else to reproduce it: the Switchboard version, the macOS version, the steps, and what an attacker gains.

## Supported versions

Fixes ship only in a new release. Switchboard checks for updates and installs them from within the app, so keep it updated.

## What counts as a vulnerability

Switchboard starts each CLI with its approval prompts off, and Codex with its sandbox off too, so an agent can run any command and change any file that your macOS account can. That is how Switchboard is designed to work, and the README says so. An agent running a command without asking is therefore not a vulnerability.

Examples of what is a vulnerability:

- A program or web page using the MCP server without its token. The server listens only on `127.0.0.1`, requires a bearer token, and checks each request's `Host` and `Origin` headers.
- Content shown in Switchboard's window, such as an agent's reply or a file in the Git view, running code in the window.
- The app installing an update that was not signed with the project's update key.

Report a vulnerability in Claude Code, Codex, or Antigravity itself to Anthropic, OpenAI, or Google.
