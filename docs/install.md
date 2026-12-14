# Install

balai requires macOS. Linux support is planned.

## Requirements

- git 2.39 or newer.
- Optional: the [GitHub CLI](https://cli.github.com) (`gh`) 2.57 or newer,
  logged in. Without it, balai can't see merged pull requests, and reports
  that check as skipped.
- Optional: [mise](https://mise.jdx.dev) 2025.1.5 or newer, for the
  `mise-prune` target. With an older mise, its dry run fails.

## Homebrew

Install balai from the Homebrew tap `osrim/tap`:

```sh
brew install osrim/tap/balai
```

The formula installs the completions for zsh, bash, and fish. To load
Homebrew's completions in your shell, see
[Homebrew Shell Completion](https://docs.brew.sh/Shell-Completion).

## From source

You need Rust 1.89 or newer. Clone the repository and install the binary:

```sh
git clone https://github.com/osrim/balai
cd balai
cargo install --locked --path .
```

Cargo puts `balai` in `~/.cargo/bin`.

## Shell completions

Homebrew installs the completions for you. After a source install,
`balai completion <shell>` prints the completion script for zsh, bash, or
fish. To load it in each new shell, set it up for yours:

- zsh: save the script to a folder in `fpath`:

  ```sh
  mkdir -p ~/.zfunc
  balai completion zsh > ~/.zfunc/_balai
  ```

  Then add these lines to `~/.zshrc`. If it already runs `compinit`, add only
  the `fpath` line, before `compinit`:

  ```sh
  fpath=(~/.zfunc $fpath)
  autoload -Uz compinit
  compinit
  ```

- bash: add this line to `~/.bashrc`:

  ```sh
  eval "$(balai completion bash)"
  ```

  Terminal on macOS starts bash as a login shell, which reads only the first
  of `~/.bash_profile`, `~/.bash_login` and `~/.profile` that exists, and not
  `~/.bashrc`. If that file does not load `~/.bashrc` yet, add this line to
  it. Create `~/.bash_profile` only when none of the three exists, because it
  would hide the other two:

  ```sh
  [ -f ~/.bashrc ] && . ~/.bashrc
  ```

- fish: save the script to the completions folder:

  ```sh
  mkdir -p ~/.config/fish/completions
  balai completion fish > ~/.config/fish/completions/balai.fish
  ```

  If you set `XDG_CONFIG_HOME`, use `$XDG_CONFIG_HOME/fish/completions` in
  both commands.

After you update balai, save the zsh or fish script again.

## Next steps

Run `balai settings`, then see [Usage](usage.md).
