# Contributing to RustyPad

Thanks for helping. The most useful thing right now is trying RustyPad on a Mac and iPad we haven't tested
and telling us how it ran.

## Report how it runs on your devices

Open an issue with the **Device report** form. It asks for your Mac, your iPad, the macOS and iPadOS
versions, and how it ran. "It worked fine" is a useful report too.

## Build and run

You need an Apple silicon Mac, Rust 1.89 or later, and Xcode 26 or its Command Line Tools (the build needs the
macOS 26 SDK).

```
git clone https://github.com/NoxForged/rustypad
cd rustypad
cargo build --release
bash packaging/make-app.sh
mkdir -p ~/Applications && cp -R target/RustyPad.app ~/Applications/
open ~/Applications/RustyPad.app
```

`make-app.sh` does not run cargo: build first. The iPad page (`src/viewer.html`) is built into the binary,
so rebuild after changing it. [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the parts fit.

## Tests

```
cargo test --release
node tests/hmac_vectors.mjs
```

The second checks the page's own SHA-256 / HMAC code against published test vectors. If you change that
code in `src/viewer.html`, copy it into `tests/hmac_vectors.mjs` too (both files mark the block). CI runs
both on every pull request.

## Pull requests

- Keep each pull request to one change, and say how you tested it, ideally on a real iPad.
- Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/), for example
  `fix(viewer): keep the picture inside a Split View window`.
- Anything that touches pairing, the network or permissions gets a careful review: see the Security
  section of the README.

## License

By contributing you agree that your work is released under the MIT License (see [LICENSE](LICENSE)).
