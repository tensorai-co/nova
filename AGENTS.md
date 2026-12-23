# Nova

A coding agent for the terminal, in Rust. `crates/core` is the agent and knows nothing about the screen. `crates/cli` is the `nova` command.

- Before you finish, `cargo test` passes and `cargo clippy --all-targets` has no warnings.
- `crates/cli/tests/exec.rs` runs the real command against a small local server. Add a test there when behavior changes.
- Requests follow OpenAI's Responses API and go through the `tensorai` library. Don't add special cases for one model or server.
- Flags, settings, events and the patch format have the same names as in Codex. The code is our own: don't copy Codex's.
- Everything that comes from a model, a file or a command goes through `render::clean` before it reaches the terminal.
- Nothing may run outside the sandbox without a yes from the person.
- Write plain, short sentences in messages and comments.
