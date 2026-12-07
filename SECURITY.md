# Security policy

WiMac is a public beta. Security fixes go into the latest 1.x release only.

## Reporting a vulnerability

Please **don't open a public issue**. Use GitHub's private vulnerability reporting instead: the repository's **Security** tab, then **Report a vulnerability**.

Include the WiMac version (Settings > About), your Windows build and steps to reproduce. A diagnostics export is helpful, but review it before attaching. We aim to reply within 7 days.

## Scope notes

- WiMac runs as your normal user, never elevated, and installs per user without admin rights.
- It makes no network connections of its own.
- Local IPC uses named events scoped to your session and data directory.
