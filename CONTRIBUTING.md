# Contributing to Proxenos

Start a branch from current `main`. Before changing behaviour, read the numbered
decision that describes it. Record changes of direction in `docs/adr/`. Use
measured CLI behaviour and public documentation as sources, and write tool names,
descriptions and instructions in the project's own words. [Architecture](docs/architecture.md)

## Run the tests

From the repository root, use the toolchain pinned in `rust-toolchain.toml`.
Run the tests with the feature set used for releases, then enable the stub CLI
and the behavioural tests that drive the compiled binary over MCP.

```sh
cargo test --locked
cargo test --locked --features test-tools
```

Provider tests replay fixture bytes through the stub. They run without starting a
real agent CLI or spending a model call.

## Add a provider fixture

Use an empty working directory and a disposable CLI profile for a manual capture.
Choose inputs you can publish. Save stdout, stderr and any relevant CLI output file
separately so the test can replay their original bytes, including line endings.
Inspect the capture for credentials, sign-in links, account identifiers, personal
paths and private prompts before adding it. If it contains private material,
repeat the capture with safe inputs. Give synthetic examples a separate name and
identify them as synthetic.

When a CLI's output changes, add a new capture under `tests/fixtures/<provider>/`.
In that directory's README, record the date, OS and architecture, CLI version,
command, relevant profile settings, exit status, any model calls and which streams
were empty. For a byte-exact excerpt, document its boundaries and the original
stream's size and SHA-256. Add a behavioural
assertion for what the capture demonstrates. [Codex capture](tests/fixtures/codex/README.md)
· [Copilot excerpt](tests/fixtures/copilot/README.md)

## Open a pull request

Use a Conventional Commit with a body explaining why the change is needed.
Rebase on current `main` and run the complete local checks, including formatting,
both Clippy configurations and coverage with `cargo-llvm-cov` 0.9.2. The project
requires 100% line coverage for the code each platform compiles. Report the tested
commit and results in the pull request. [Exact commands](AGENTS.md#commands)
