# Keep the config in XDG_CONFIG_HOME on macOS

balai reads its config from `$XDG_CONFIG_HOME/balai/config.toml`, which
defaults to `~/.config/balai/config.toml`, even on macOS. The macOS-native
location is `~/Library/Application Support`, which is what the `dirs` crate
returns. Developer CLIs such as gh, mise, starship, and Worktrunk use
`~/.config` on macOS, and balai's users keep their dotfiles there. balai
resolves the path with std, so it doesn't depend on `dirs`.
