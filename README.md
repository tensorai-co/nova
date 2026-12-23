# Nova

Nova is a coding agent for your terminal. Give it a task in your own words, and it reads your project, changes files, runs your tests and tells you what it did.

It works with any model on [TensorAI](https://tensorai.co), and with models on your own computer.

## Install

You need [Rust](https://rustup.rs). Nova runs on macOS and Linux, and on Windows in WSL.

```bash
cargo install --git https://github.com/tensorai-co/nova nova-cli
```

On Linux, also install Bubblewrap, which Nova's sandbox uses: `sudo apt install bubblewrap`.

Get a key from your TensorAI dashboard, then set it:

```bash
export TENSORAI_API_KEY="your-key"
```

## Use it

Go to your project and start Nova:

```bash
nova
```

The first time, it asks which model to use. Then type what you want, such as `the login test fails, find out why and fix it`. Press Esc to stop it, and type `/` to see the commands.

| Command | What it does |
|---|---|
| `nova "fix the login test"` | Start with a task |
| `nova resume` | Carry on with an earlier session. `--last` takes the newest one from this folder |
| `nova exec "explain this project"` | Do one task without the screen, and print the answer |

| Inside Nova | What it does |
|---|---|
| `/model` | Change the model, or how much it thinks |
| `/permissions` | Change what it can do without asking |
| `/diff` | Show what changed since the last commit |
| `/compact` | Summarize the conversation to free up room |
| `/status` | Show the model, folder, permissions and tokens |
| `/new`, `/quit` | Start again, or leave |

## What it can do without asking

Your operating system limits every command Nova runs and every file it changes: with Seatbelt on macOS, and Bubblewrap on Linux. If that can't start, Nova stops.

| `--sandbox` | What commands can do |
|---|---|
| `read-only` | Read files. The default for `nova exec` |
| `workspace-write` | Also change files in this folder and the temporary ones. The default for `nova` |
| `danger-full-access` | Anything. There's no sandbox |

- Commands can't use the network, unless you turn that on.
- The `.git` folder is read-only, so Nova asks before it commits.
- When Nova needs more, it shows you the exact command and waits for your answer. `nova exec` can't ask, so it refuses.
- Commands can read any file you can read, and the model sees what they print. Commands don't get your API key.

## In scripts

```bash
git diff | nova exec "review this change"
nova exec --sandbox workspace-write "update the changelog"
```

Progress goes to stderr and the answer to stdout.

| Option | What it does |
|---|---|
| `--json` | Print what happens as JSON, one event per line |
| `-o FILE` | Also save the answer to a file |
| `--output-schema FILE` | Make the answer JSON that fits a schema |

## Settings

Settings are in `~/.nova/config.toml`, and all of them are optional. `-c key=value` changes one for a single run.

```toml
model = "qwen3.8-27b"
model_reasoning_effort = "high"     # none, minimal, low, medium, high, xhigh or max
sandbox_mode = "workspace-write"
approval_policy = "on-request"      # or never
web_search = "live"                 # or disabled
model_context_window = 131072       # summarize before the conversation gets longer than this

[sandbox_workspace_write]
network_access = true
writable_roots = ["/Users/me/.cache"]   # more folders that commands may change
```

Put instructions for a project in a file called `AGENTS.md`: how to run its tests, or rules to follow. Nova reads the ones from the project's top folder down to where you are, after your own in `~/.nova/AGENTS.md`.

## Your own server

Nova works with any server that has OpenAI's Responses API, such as llama.cpp or vLLM:

```bash
llama-server -m model.gguf --jinja --ctx-size 65536 --port 8000
```

```bash
export TENSORAI_BASE_URL="http://localhost:8000/v1"
nova
```

Or set `base_url` in the settings.

## Which model

Nova doesn't pick for you. A few things help:

- Choose a model that's made to use tools. Small ones do fine with questions and small fixes. Bigger ones finish longer tasks more often.
- Longer tasks need more context: 64K tokens or more is comfortable.
- If a model gets stuck, try `/model`. The conversation carries on with the new one.

## Development

```bash
cargo test
cargo run -- "a task"
```

`crates/core` is the agent: its loop, tools, sandbox and sessions. `crates/cli` is the `nova` command and its screen.

## License

MIT
