sshd is a workspace on the crates of `platform`: `tizenforge-sshd` is the service app, `tizenforge-ssh-ui` is the app with the screen, and `tizenforge-ssh-core` has the files between them. The `lib.nativeApp` function of `loader` packages them two times: `.#user` works without root on port 2222, and loader gives `.#root` the `root` context for port 22. [README.md](README.md) describes the package and the keys.

While you change code, use the dev shell of loader. Run `nix flake check` before a commit:

```sh
nix develop ../loader
cargo build --release
nix run .#pack
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

Do not log authorized keys, codes or other private data. Each `unsafe` block has a `// SAFETY:` comment.

After a change of the screen, look at the pictures of `preview/run <out folder>`.

To test a change of `platform` or `loader` that is not pushed, follow [Test a local change](https://github.com/TizenForge/platform#test-a-local-change).
