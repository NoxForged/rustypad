# Security

## Reporting a problem

Please report security problems privately, not in a public issue: open the repository's **Security** tab and
choose **Report a vulnerability**. Say what you did, what happened, and which RustyPad and macOS versions you
used. Don't include your pairing link or QR code.

RustyPad is a small project, so fixes go into the next release rather than into older versions: only the
latest release is supported.

## What RustyPad protects, and what it doesn't

The README's [Security](README.md#security) section says what the pairing protects and where it stops. In
short: RustyPad is made for a local network you trust. The video is encrypted and the pairing key is never
sent, but the iPad page itself is served over plain HTTP, so someone who can take over the Mac's address or
name on the same network can serve the iPad a fake page. That limit is known and documented; a way around the
pairing that doesn't need that position on the network is a bug we want to hear about.
