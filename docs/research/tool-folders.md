# Where developer tools store repository and worktree folders

Research for OSR-703 and OSR-744, gathered on 2026-12-10. This page lists, for
each developer tool, whether it stores a repositories folder, a worktrees
folder, or a list of known projects, and where balai can read it on macOS. It
states facts and recommends nothing.

Each fact carries one of these marks:

- **(D)** documented: the tool's official docs say it.
- **(S)** read from source: the tool's public source code says it.
- **(O)** observed on this Mac: read from a file or a command on the research
  machine. Paths use `~` for the home folder.
- **(I)** inferred: not stated by a source. The text says from what.

Terms on this page:

- **Repositories folder:** the folder where the tool puts new clones or new
  projects.
- **Worktrees folder:** the folder where the tool creates git worktrees.
- **Known projects:** a list of the folders the person opened or added.

## Summary

| Tool | Repositories folder | Worktrees folder | Config path (macOS) | Format | Key | Default | Stability |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T3 Code | Yes | Yes | `~/.t3/userdata/settings.json` | JSON | `addProjectBaseDirectory`, `worktreesDirectory`, `previousWorktreesDirectories` | No repositories folder. Worktrees in `~/.t3/worktrees` | File path documented, keys read from source |
| Worktrunk | No | Yes, as a path template | `~/.config/worktrunk/config.toml` | TOML | `worktree-path`, `[projects."<id>"].worktree-path` | `{{ repo_path }}/../{{ repo }}.{{ branch \| sanitize }}` (a sibling of the repository) | Documented |
| Orca | Suggestion only | Yes | `~/Library/Application Support/orca/profiles/<profile>/profile-state.db` | SQLite, JSON payload | table `profile_state_documents`, domain `settings`, keys `workspaceDir`, `nestWorkspaces`, `workspaceDirHistory` | Worktrees in `~/orca/workspaces`. New projects suggested in `~/orca/projects` | Undocumented, internal |
| Conductor | Not found | Yes | Not found (app data in `~/Library/Application Support/com.conductor.app`) | Not found | Not found | `~/conductor/workspaces/<repo>/<workspace>` | Default documented, setting storage undocumented |
| Codex app | No | Yes | `$CODEX_HOME/config.toml` for the worktree root. `~/.codex/.codex-global-state.json` for known projects | TOML, JSON | `[desktop]` key `git-worktree-root`. In the state file: `electron-saved-workspace-roots`, `local-projects` | `$CODEX_HOME/worktrees`, so `~/.codex/worktrees` | Default documented, key read from source, state file undocumented |
| Codex CLI | No | Yes, shared with the app | `~/.codex/config.toml` | TOML | `[projects."<path>"]`, `[desktop]` key `git-worktree-root` | `$CODEX_HOME/worktrees` | Documented, worktree root read from source |
| Claude Code | No | Yes, per repository | `~/.claude/settings.json`, `~/.claude.json` | JSON | `worktree.location` (Desktop SSH sessions only), `projects` | `<repo>/.claude/worktrees/<name>` | Documented |
| Claude Desktop | No | Yes | Not found (app data in `~/Library/Application Support/Claude`) | Not found | Not found | `<project-root>/.claude/worktrees/` | Default documented, setting storage undocumented |
| Cursor | No | Yes, fixed | None | None | None | `~/.cursor/worktrees/<repo>/<name>` (forum answer and a Cursor log), `~/.grok/worktrees/<repo>/<name>` for the terminal UI (docs) | Path not in the official docs |
| VS Code | Yes | Per repository, remembered | `~/Library/Application Support/Code/User/settings.json`, `.../User/globalStorage/state.vscdb` | JSON with comments, SQLite | `git.defaultCloneDirectory`, `git.scanRepositories`. In SQLite: `ItemTable` key `vscode.git` | Clone dialog opens in `~`. Worktrees in `<parent>/<repo>.worktrees/<name>` | Settings documented, SQLite state internal |
| Zed | No | Yes, relative | `~/.config/zed/settings.json`, `~/Library/Application Support/Zed/db/0-stable/db.sqlite` | JSON with comments, SQLite | `git.worktree_directory`. In SQLite: table `workspaces`, column `paths` | `../worktrees`, so `<parent>/worktrees/<repo>/` | Setting in default settings, SQLite internal |
| GitHub Desktop | Yes | No | Electron local storage of the app | LevelDB | `last-clone-location` | `~/Documents/GitHub` | Undocumented, internal |
| GitHub CLI | No | No | `~/.config/gh/config.yml` | YAML | None | Clones into the current folder | Documented |
| `ghq` | Yes | No | git config (`~/.gitconfig`) | git config | `ghq.root`, env `GHQ_ROOT` | `~/ghq` | Documented |
| JetBrains IDEs | Yes | Not found | `~/Library/Application Support/JetBrains/<product><version>/options/` | XML | `ide.general.local.xml`: `defaultProjectDirectory`. `recentProjects.xml`: `lastProjectLocation`. `vcs-inputs.xml`: `cloneParentDir` | `~/<Product>Projects`, such as `~/IdeaProjects` | Config folder documented, files read from source |
| `gwq` | No | Yes | `~/.config/gwq/config.toml` | TOML | `worktree.basedir` | `~/worktrees` | Documented |
| git-worktree-runner | No | Yes | git config, `.gtrconfig` | git config | `gtr.worktrees.dir` | `<repo-name>-worktrees`, a sibling of the repository | Documented |
| Claude Squad | No | Yes, fixed | `~/.claude-squad/config.json` | JSON | None | `~/.claude-squad/worktrees` | Read from source |
| OpenCode | No | Yes | `opencode.json` or `opencode.jsonc` | JSON with comments | `worktree.directory` | Not verified | Setting documented |
| Gemini CLI | No | Yes, per repository | None | None | None | `<repo>/.gemini/worktrees/<name>` | Documented, experimental |
| Windsurf | No | Yes, fixed | None | None | None | `~/.windsurf/worktrees/<repo_name>` | Documented |
| Vibe Kanban | No | Yes | Not found | Not found | Not found | `$TMPDIR/vibe-kanban/worktrees` | Default documented |
| Herdr | No | Yes | `~/.config/herdr/config.toml` | TOML | `[worktrees]` key `directory` | `~/.herdr/worktrees` | Documented |
| RepoBar | Yes | Per repository | `~/Library/Preferences/com.steipete.repobar.plist` | Property list, with the settings as JSON in a data value | `com.steipete.repobar.settings`, then `settings.localProjects.rootPath` and `settings.localProjects.worktreeFolderName` | No repositories folder until set. Worktrees in `<repo>/.work/<branch>` | Setting documented, storage read from source |
| Kiro | Yes, from VS Code | Per repository, from VS Code | `~/Library/Application Support/Kiro/User/settings.json` | JSON with comments | `git.defaultCloneDirectory` | Clone dialog opens in `~` | Inferred from its Code OSS base |
| GitHub Copilot CLI | No | Yes, as a path template | `~/.copilot/settings.json` | JSON | `worktreePathTemplate` | `<repo>.worktrees/<branchSlug>` (a sibling of the repository) | Documented in the CLI's help |
| GitKraken CLI | No | No | `~/.gk/repoMapping.json` for known projects | JSON | None | `gk ws clone` takes the folder as an argument | Undocumented |
| Rex | No | No | `~/.config/rex/init.lua` | Lua | None | None | Documented |

## Depths

The depth is the number of levels from a tool's folder down to a repository or
worktree. This table covers the tools that name one folder.

| Tool | Folder | Layout below the folder | Depth | Source |
| --- | --- | --- | --- | --- |
| `gwq` | Worktrees | `<host>/<owner>/<repo>/<branch>` | 4 with the default `naming.template` | D, S |
| Codex app and CLI | Worktrees | `<bucket>/<repo>`, the bucket being 4 hex characters | 2 | S |
| Cursor | Worktrees | `<repo>/<name>` | 2 | Forum log, D for one subfolder per workspace |
| Herdr | Worktrees | `<repo>/<branch-slug>` | 2 | D, S |
| RepoBar | Repositories | `<repo>` for its clones. Its scan looks up to 4 levels down | 1 | S |
| Kiro | Repositories | `<repo>`, as VS Code | 1 | I |

## T3 Code

T3 Code stores both folders, each as one key in a JSON file.

- **Settings file:** `<t3-home>/userdata/settings.json`, which is
  `~/.t3/userdata/settings.json` by default. T3 Code reads the file as soon as
  it's saved. (D:
  [`docs/user/tools.md`](https://github.com/pingdotgg/t3code/blob/main/docs/user/tools.md))
- **Home folder:** `~/.t3`, unless `T3CODE_HOME` or `--base-dir` names another.
  (S:
  [`apps/server/src/os-jank.ts`](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/os-jank.ts),
  `resolveBaseDir`. D:
  [`docs/user/diagnostics.md`](https://github.com/pingdotgg/t3code/blob/main/docs/user/diagnostics.md))
- **Worktrees folder:** the key `worktreesDirectory`, a string. Its default is
  `""`, which means `<t3-home>/worktrees`. (S:
  [`packages/contracts/src/settings.ts`](https://github.com/pingdotgg/t3code/blob/main/packages/contracts/src/settings.ts),
  [`apps/server/src/config.ts`](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/config.ts)
  `worktreesDir: join(baseDir, "worktrees")`)
- **How the value resolves:** T3 Code expands `~`, ignores a value that isn't
  absolute or that names a filesystem root, and falls back to the default for
  `""`. (S:
  [`apps/server/src/worktreesDirectory.ts`](https://github.com/pingdotgg/t3code/blob/main/apps/server/src/worktreesDirectory.ts),
  `resolveWorktreesDirectory`)
- **Earlier worktrees folders:** the key `previousWorktreesDirectories`, an
  array of strings that the server maintains. T3 Code still manages worktrees
  under these folders and under the default folder. (S: `settings.ts`,
  `worktreesDirectory.ts` `managedWorktreesDirectories`)
- **Layout:** a managed worktree sits exactly two levels below a worktrees
  folder. (S: `worktreesDirectory.ts`, `makeIsManagedWorktreePath`.) On this
  Mac the two levels are `<repo>/<name>`. (O: `~/.t3/worktrees`)
- **Repositories folder:** the key `addProjectBaseDirectory`, a string with
  default `""`. It's the starting folder of the Add project dialog. With
  `ghqCloneLayout` set to `true`, clones default to
  `<addProjectBaseDirectory>/<host>/<owner>/<repo>`. (S: `settings.ts`)
- **On this Mac:** `worktreesDirectory` is `~/worktrees`,
  `previousWorktreesDirectories` is `["~/repositories"]`, and
  `addProjectBaseDirectory` is `~/repositories`. The values are stored as
  absolute paths. (O: `~/.t3/userdata/settings.json`)
- **Known projects:** the state database is
  `<t3-home>/userdata/statev2.sqlite`. (S: `config.ts`.) Its tables weren't
  read.
- **Stability:** the file path is documented. The folder keys aren't in the
  user docs, and they come from the settings schema in the source. The app is
  in beta, version 0.1.15 here. (O: `Info.plist`)
- **Installed when:** `~/.t3` exists, or an app with bundle identifier
  `com.t3tools.t3code` exists. Here the app is
  `/Applications/T3 Code (Beta).app` and the CLI is `~/.t3/bin/t3`. (O)

## Worktrunk

Worktrunk stores no folder. It stores a path template for worktrees.

- **Settings file:** `~/.config/worktrunk/config.toml`, or under
  `$XDG_CONFIG_HOME` when set. `WORKTRUNK_CONFIG_PATH` overrides the location.
  (D: [worktrunk.dev/config](https://worktrunk.dev/config/))
- **Key:** `worktree-path`, a template with the variables `repo_path`, `repo`,
  `owner`, and `branch`. `WORKTRUNK_WORKTREE_PATH` overrides it. (D: same page)
- **Default:** `{{ repo_path }}/../{{ repo }}.{{ branch | sanitize }}`. A
  worktree of `~/code/myproject` on `feature/auth` lands in
  `~/code/myproject.feature-auth`. (D: same page)
- **Per-project override:** `[projects."<host>/<owner>/<repo>"]` takes its own
  `worktree-path`, which replaces the global value. (D: same page)
- **Other documented shapes:** a path inside the repository
  (`.worktrees/{{ branch | sanitize }}`) and an absolute folder
  (`~/worktrees/{{ repo }}/{{ branch | sanitize }}`). (D: same page)
- **System config:** `/Library/Application Support/worktrunk/config.toml`,
  optional. (O: `wt config show`)
- **Read without parsing:** `wt config show` prints the user config and its
  path. (D, O)
- **On this Mac:** the config sets no `worktree-path`, so the default applies.
  (O: `~/.config/worktrunk/config.toml`, wt v0.84.0)
- **Stability:** documented. The version is below 1.0.
- **Installed when:** `wt` is on `PATH` (here `/opt/homebrew/bin/wt`), or the
  config file exists. (O)

## Orca

Orca stores a worktrees folder in a SQLite database. It has no file meant for
other programs.

- **Key:** `workspaceDir` in the global settings. (S:
  [`src/shared/orca-profiles/constants.ts`](https://github.com/stablyai/orca/blob/main/src/shared/orca-profiles/constants.ts))
- **Default:** `~/orca/workspaces`. (S: `constants.ts`,
  `getDefaultWorkspaceDir`. O: the folder exists and the setting holds it.)
- **Layout:** `nestWorkspaces`, `true` here, places each worktree under a
  folder for its repository. (S:
  [`src/shared/worktree/paths/orca-workspace-layout.ts`](https://github.com/stablyai/orca/blob/main/src/shared/worktree/paths/orca-workspace-layout.ts).
  O: settings payload. The exact folder shape is inferred from the key name.)
- **Relative values:** `workspaceDir` can be relative to the repository, such
  as `.orca/worktrees`. (S: comment in
  [`src/main/runtime/repositories/default-create-project-parent.ts`](https://github.com/stablyai/orca/blob/main/src/main/runtime/repositories/default-create-project-parent.ts))
- **Earlier folders:** `workspaceDirHistory`, an array, empty here. (S, O)
- **Repositories folder:** none stored. Create project suggests
  `~/orca/projects`, or `workspaceDir` when the person changed it to an
  absolute path. (S: `default-create-project-parent.ts`)
- **Where it lives:**
  `~/Library/Application Support/orca/profiles/<profile>/profile-state.db`,
  SQLite. The table `profile_state_documents` has one row per `domain`, with a
  JSON `payload`. The domain `settings` holds the keys above. The profile here
  is `local-default`, and
  `~/Library/Application Support/orca/orca-profile-index.json` holds
  `activeProfileId` and `profiles`. (O)
- **Known projects:** the domain `repos` in the same table is a JSON array,
  and each entry has a `path`. (O)
- **Reading it:** `sqlite3 -readonly` on the live file failed with "unable to
  open database file" in the research sandbox. A copy of the file opened. (O)
- **Stability:** undocumented and internal. The database has `user_version` 3
  and a `schemaVersion` row, and a backup file from a migration sits next to
  it. (O)
- **Installed when:** `/Applications/Orca.app` exists with bundle identifier
  `com.stablyai.orca`, or `orca` is on `PATH`, or
  `~/Library/Application Support/orca` exists. Version 1.4.299 here. (O)

## Conductor

Conductor documents its default worktrees folder. Where it stores a changed
folder wasn't found.

- **Worktrees folder:** workspaces "are usually created under
  `~/conductor/workspaces/<repo name>/<workspace name>`". (D:
  [Isolated workspaces](https://www.conductor.build/docs/concepts/workspaces-and-branches))
- **Older layout:** older repositories can still have workspaces inside a
  `.conductor` folder under the repository root. (D:
  [conductor.build/llms-full.txt](https://www.conductor.build/llms-full.txt),
  "Old nested `.conductor` workspaces")
- **A setting exists:** the "default workspace location" lives in user
  settings. (D:
  [agent skill](https://www.conductor.build/.well-known/agent-skills/conductor/SKILL.md).)
  The docs name no file or key for it.
- **App data:** Conductor stores files at
  `~/Library/Application Support/com.conductor.app` and `~/conductor`. (D:
  [FAQ](https://www.conductor.build/docs/faq))
- **Settings files:** `~/.conductor/settings.managed.toml` holds an
  organization's managed settings. Earlier versions read
  `~/.conductor/settings.toml`, which the app imports once and then ignores.
  (D: [Configure settings](https://www.conductor.build/docs/guides/configure-settings))
- **Repositories folder:** the docs name no folder for a repository cloned
  from a URL.
- **Stability:** the default path is documented, with the word "usually".
- **Installed when:** `~/Library/Application Support/com.conductor.app` or
  `~/conductor` exists. (I: from the documented paths.) Conductor isn't
  installed on this Mac. (O)

## Codex app and CLI

The Codex app and the CLI share one worktrees folder. Neither has a
repositories folder. Both keep a list of known projects.

- **Worktrees folder:** the app creates managed worktrees under
  `$CODEX_HOME/worktrees` by default. **Settings > Worktrees > Worktree root**
  changes it. (D:
  [Worktrees](https://developers.openai.com/codex/app/worktrees), which
  redirected to
  [learn.chatgpt.com](https://learn.chatgpt.com/docs/environments/git-worktrees)
  on 2026-12-10)
- **`CODEX_HOME`:** defaults to `~/.codex`. (D:
  [Advanced config](https://developers.openai.com/codex/config-advanced))
- **Where the worktree root is stored:** the key `git-worktree-root` in the
  `[desktop]` table of `$CODEX_HOME/config.toml`. It must be an absolute path.
  An empty or missing value means `$CODEX_HOME/worktrees`. The same table
  holds `worktree-auto-cleanup-enabled` (default `true`) and
  `worktree-keep-count` (default 15). (S:
  [`codex-rs/worktree/src/settings.rs`](https://github.com/openai/codex/blob/main/codex-rs/worktree/src/settings.rs),
  `from_desktop_config`, and
  [`codex-rs/exec/src/lib.rs`](https://github.com/openai/codex/blob/main/codex-rs/exec/src/lib.rs),
  which passes `config_toml.desktop`.) The source says these settings are
  "shared with Desktop". That the app writes the key there, and not only reads
  it, is inferred from that comment. (I.) `config.toml` here has no
  `[desktop]` table. (O)
- **Layout:** `<root>/<bucket>/<repo>`. The bucket is the first 4 hex
  characters of a random UUID, and `<repo>` is the folder name of the source
  repository. A test states "Desktop expects the repository name underneath
  the hash bucket". On macOS the root gets a `.metadata_never_index` file. (S:
  [`codex-rs/worktree/src/paths.rs`](https://github.com/openai/codex/blob/main/codex-rs/worktree/src/paths.rs)
  `allocate_worktree_root`,
  [`codex-rs/worktree/tests/worktree.rs`](https://github.com/openai/codex/blob/main/codex-rs/worktree/tests/worktree.rs))
- **CLI worktrees:** `codex --worktree` runs a session in a new managed
  worktree. (O: `codex --help`.) The CLI uses the app's root and leaves
  automatic cleanup off. (S: `settings.rs`, `for_cli`)
- **Known projects, CLI:** `~/.codex/config.toml` has one
  `[projects."<absolute path>"]` table per trusted project or worktree, with
  `trust_level`. (D:
  [Config reference](https://developers.openai.com/codex/config-reference),
  `projects.<path>.trust_level`. O: three tables here.)
- **Known projects, app:** `~/.codex/.codex-global-state.json` has
  `electron-saved-workspace-roots` (an array of path strings, 16 here),
  `active-workspace-roots`, and `local-projects` (an object whose entries have
  `id`, `name`, and `rootPaths`). (O)
- **Stability:** `config.toml` and the default worktrees folder are
  documented. The global state file is undocumented.
- **Installed when:** `codex` is on `PATH` (codex-cli 0.175.0 here), or
  `~/.codex` exists. `~/Library/Application Support/com.openai.codex` and
  `~/Library/Application Support/Codex` exist here although no Codex app is in
  `/Applications`, so those folders alone don't prove the app is installed.
  `~/.codex/worktrees` doesn't exist here. (O)

## Claude Code and Claude Desktop

Claude Code creates worktrees inside each repository. It stores no
repositories folder.

- **Worktrees folder, CLI:** `claude --worktree <name>` creates
  `<repo>/.claude/worktrees/<name>/` on a branch named `worktree-<name>`.
  Subagent worktrees go to the same folder. (D:
  [Worktrees](https://code.claude.com/docs/en/worktrees))
- **Changing it, CLI:** a `WorktreeCreate` hook replaces the git logic and can
  place worktrees elsewhere. No setting moves the default for local CLI
  sessions. (D: same page)
- **Worktrees folder, Desktop:** `<project-root>/.claude/worktrees/` by
  default. For local sessions, **Worktree location** in **Settings > Code** or
  **Settings > Claude Code** changes it. (D:
  [Desktop](https://code.claude.com/docs/en/desktop))
- **`worktree.location`:** a key in `~/.claude/settings.json` that sets where
  Desktop SSH sessions create worktrees on the remote machine. With
  `~/worktrees`, a worktree's path is
  `~/worktrees/<project>-<id>/<worktree-name>`. (D: same page, and
  [Settings reference](https://code.claude.com/docs/en/settings-reference#worktree-location))
- **Where Desktop stores the local Worktree location:** not found. The files
  `config.json` and `claude_desktop_config.json` in
  `~/Library/Application Support/Claude` hold no such key on this Mac, where
  the setting was never changed. (O)
- **Known projects:** `~/.claude.json` has a `projects` object keyed by
  absolute path (37 entries here) and a `githubRepoPaths` key.
  `~/.claude/projects/` has one folder per project. (D:
  [The .claude directory](https://code.claude.com/docs/en/claude-directory).
  O: key names and count.)
- **Config folder:** `CLAUDE_CONFIG_DIR` moves `~/.claude` and `.claude.json`.
  (D: same page)
- **Stability:** documented.
- **Installed when:** `claude` is on `PATH` (2.1.340 here, at
  `~/.local/bin/claude`), or `~/.claude` exists. For Desktop,
  `~/Library/Application Support/Claude` exists here although no Claude app is
  in `/Applications`. (O)

## Cursor

Cursor creates worktrees in a fixed folder and has no setting for it.

- **Docs moved:** on 2026-12-10, `cursor.com/docs/configuration/worktrees`
  redirected to
  [docs.grok.com/build/agents-window/configuration/worktrees](https://docs.grok.com/build/agents-window/configuration/worktrees),
  and the page calls the product Grok Build. It keeps the file name
  `.cursor/worktrees.json` and the `cursor.*` settings. (O)
- **Worktrees folder, Agents Window:** the page speaks of one "machine
  worktree root" with a subfolder per workspace, and doesn't give its path.
  (D.) A forum answer from January 2026 says the path is fixed at
  `~/.cursor/worktrees` and that no setting changes it. (Forum, not official
  docs:
  [Configure worktree location](https://forum.cursor.com/t/configure-worktree-location/149222))
- **Layout:** `~/.cursor/worktrees/<repo>/<name>`. A Cursor log posted in
  January 2026 shows the `worktreePath`
  `/Users/myuser/.cursor/worktrees/myrepo/wws`. (Forum, not official docs:
  [Worktrees.json does not work - MacOS](https://forum.cursor.com/t/worktrees-json-does-not-work-macos/148649).)
  The docs speak of "the machine worktree root" and "each workspace
  subdirectory", which matches one folder level per repository. (D: the
  Agents Window page)
- **Worktrees folder, terminal UI:** `~/.grok/worktrees/<repo>/<name>`. (D:
  [Worktrees in the Terminal UI](https://docs.grok.com/build/features/worktrees))
- **Related settings:** `cursor.worktreeCleanupIntervalHours` and
  `cursor.worktreeMaxCount` (default 25 for the machine) control Cursor's own
  cleanup. Cleanup doesn't read git status. (D: the Agents Window page)
- **Per-repository file:** `.cursor/worktrees.json` configures setup commands,
  not the location. (D: same page)
- **Stability:** the path of the Agents Window root isn't in the official
  docs.
- **Installed when:** not verified. `~/.cursor` existing is a likely sign.
  (I.) Cursor isn't installed on this Mac. (O)

## VS Code

VS Code stores a repositories folder as a setting, and remembers a worktrees
folder for each repository.

- **Repositories folder:** `git.defaultCloneDirectory`, type string or null,
  default `null`, scope `machine`. (S:
  [`extensions/git/package.json`](https://github.com/microsoft/vscode/blob/main/extensions/git/package.json))
- **When unset:** the clone dialog opens in the home folder. A leading `~` in
  the value expands to the home folder. (S:
  [`extensions/git/src/cloneManager.ts`](https://github.com/microsoft/vscode/blob/main/extensions/git/src/cloneManager.ts))
- **Scan folders:** `git.scanRepositories` (array, default `[]`) lists paths
  to search for repositories, and `git.repositoryScanMaxDepth` defaults to 1.
  Both have scope `resource`, so a workspace can set them too. (S:
  `package.json`)
- **Settings file:** `~/Library/Application Support/Code/User/settings.json`,
  JSON with comments. (D:
  [User and workspace settings](https://code.visualstudio.com/docs/configure/settings).
  O: the file exists and sets none of these keys.)
- **Worktrees folder:** a new worktree goes to
  `<parent of repo>/<repo name>.worktrees/<worktree name>` by default. After
  the person picks another parent once, the git extension remembers it for
  that repository under the key `worktreeRoot:<repository root>` in its global
  state. (S:
  [`extensions/git/src/repository.ts`](https://github.com/microsoft/vscode/blob/main/extensions/git/src/repository.ts),
  [`extensions/git/src/commands.ts`](https://github.com/microsoft/vscode/blob/main/extensions/git/src/commands.ts))
- **Where the global state lives:**
  `~/Library/Application Support/Code/User/globalStorage/state.vscdb`, SQLite,
  table `ItemTable`, key `vscode.git`, with a JSON value. On this Mac the
  value has one key, `git.repositoryCache`, a list of pairs of a remote URL
  and the local paths of its clones. (O.) `sqlite3 -readonly` read it.
- **Known projects:** `git.repositoryCache` above. The key
  `history.recentlyOpenedPathsList` isn't in `state.vscdb` here. (O)
- **Stability:** the settings are public. The SQLite state is internal.
- **Installed when:** an app with bundle identifier `com.microsoft.VSCode`
  exists (version 1.149.0 here), or
  `~/Library/Application Support/Code` exists. (O.) Forks keep the layout
  under another folder name, such as `~/Library/Application Support/Kiro`.
  (O.) See [Kiro](#kiro).

## Zed

Zed stores a worktrees folder as a relative setting. It has no repositories
folder.

- **Key:** `git.worktree_directory`, default `"../worktrees"`, relative to the
  repository's working directory. (S:
  [`assets/settings/default.json`](https://github.com/zed-industries/zed/blob/main/assets/settings/default.json))
- **Resolution:** when the resolved folder is outside the project, Zed appends
  the project's folder name. A project at `~/code/zed` gets its worktrees
  under `~/code/worktrees/zed/`. A value inside the project, such as
  `.git/zed-worktrees`, gets no extra folder. (S: comment in `default.json`)
- **Settings file:** `~/.config/zed/settings.json`, JSON with comments. (D:
  [Configuring Zed](https://zed.dev/docs/configuring-zed). O: the file here
  doesn't set the key.)
- **Known projects:**
  `~/Library/Application Support/Zed/db/0-stable/db.sqlite`, table
  `workspaces`, column `paths` (68 rows here). The database also has the
  tables `archived_git_worktrees` and `trusted_worktrees`. (O)
- **Stability:** the setting is in the default settings file. The database is
  internal.
- **Installed when:** an app with bundle identifier `dev.zed.Zed` exists
  (version 1.32.0 here), or `zed` is on `PATH`, or `~/.config/zed` exists. (O)

## GitHub Desktop

GitHub Desktop remembers the last clone folder. It has no worktrees folder.

- **Repositories folder:** the local storage key `last-clone-location`. When
  it's empty, the default is `<Documents>/GitHub`, so `~/Documents/GitHub`.
  The app updates the key to the folder of the latest clone. (S:
  [`app/src/ui/lib/default-dir.ts`](https://github.com/desktop/desktop/blob/development/app/src/ui/lib/default-dir.ts))
- **Where it lives:** Electron keeps local storage as LevelDB files under the
  app's data folder, expected at
  `~/Library/Application Support/GitHub Desktop/Local Storage/leveldb`. (I:
  from Electron's layout. Not verified, because the app isn't installed here.)
- **Stability:** undocumented and internal. LevelDB isn't meant to be read
  while the app runs. (I)
- **Installed when:** not verified here.

## GitHub CLI

The GitHub CLI stores no folder.

- **Clone target:** `gh repo clone <repo> [<directory>]` clones into the
  current folder, or into the directory argument. (D:
  [gh repo clone](https://cli.github.com/manual/gh_repo_clone))
- **Config:** `~/.config/gh/config.yml`, YAML. Its keys here are `api_host`,
  `git_protocol`, `editor`, `prompt`, `prefer_editor_prompt`,
  `expiring_credentials`, `pager`, `http_unix_socket`, `browser`, `clipboard`,
  `color_labels`, `accessible_colors`, `accessible_prompter`, `spinner`, and
  `telemetry`. None names a folder. (O: `gh config list`, gh 2.106.1. D:
  [gh config](https://cli.github.com/manual/gh_config))
- **Installed when:** `gh` is on `PATH`. (O)

## `ghq`

`ghq` stores a repositories folder in git config.

- **Key:** `ghq.root`. It defaults to `~/ghq`. It can have several values, and
  the last one is the primary root, where new clones go. (D:
  [README](https://github.com/x-motemen/ghq/blob/master/README.adoc))
- **Override:** the environment variable `GHQ_ROOT`, when set, is the only
  root. (D: same page)
- **Layout:** `<root>/<host>/<user>/<repo>`, such as
  `~/ghq/github.com/x-motemen/ghq`. (D: same page)
- **Read it:** `ghq root --all` prints every root, and
  `git config --get-all ghq.root` reads the key without `ghq`. (D: `ghq root`
  is in the README's synopsis. I: the `git config` call, from the key being
  plain git config.)
- **Stability:** documented.
- **Installed when:** `ghq` is on `PATH`, or `ghq.root` is set. Neither is
  true on this Mac. (O)

## JetBrains IDEs

JetBrains IDEs store a default project folder and the last clone folder, in
XML files of each product and version.

- **Config folder:** `~/Library/Application Support/JetBrains/<product><version>`,
  such as `IntelliJIdea2026.3`. Settings files sit in its `options` folder.
  (D:
  [Directories used by the IDE](https://www.jetbrains.com/help/idea/directories-used-by-the-ide-to-store-settings-caches-plugins-and-logs.html))
- **Default project folder:** `defaultProjectDirectory`, in the component
  `GeneralLocalSettings`, file `ide.general.local.xml`. Older versions kept it
  in `GeneralSettings`, file `ide.general.xml`, and the IDE migrates it. (S:
  [`GeneralLocalSettings.kt`](https://github.com/JetBrains/intellij-community/blob/master/platform/ide-core/src/com/intellij/ide/GeneralLocalSettings.kt),
  [`GeneralSettings.kt`](https://github.com/JetBrains/intellij-community/blob/master/platform/ide-core/src/com/intellij/ide/GeneralSettings.kt))
- **Order:** the IDE uses `defaultProjectDirectory` when set, then the last
  project creation location from `RecentProjectsManager` (file
  `recentProjects.xml`, `lastProjectLocation`), then `~/<Product>Projects`.
  (S:
  [`ProjectUtil.kt`](https://github.com/JetBrains/intellij-community/blob/master/platform/platform-impl/src/com/intellij/ide/impl/ProjectUtil.kt)
  `getBaseDir`,
  [`RecentProjectsManagerBase.kt`](https://github.com/JetBrains/intellij-community/blob/master/platform/platform-impl/src/com/intellij/ide/RecentProjectsManagerBase.kt))
- **Default names:** `IdeaProjects`, `PycharmProjects`, `RubymineProjects`,
  `WebstormProjects`, `PhpstormProjects`, `GolandProjects`, `CLionProjects`,
  `RiderProjects`, `RustProjects`, `DataGripProjects`, and
  `AndroidStudioProjects`, each in the home folder. (S:
  [`ApplicationNamesInfo.java`](https://github.com/JetBrains/intellij-community/blob/master/platform/core-api/src/com/intellij/openapi/application/ApplicationNamesInfo.java),
  `getDefaultProjectDirectoryName`)
- **Clone folder:** `cloneParentDir`, in the component `GitRememberedInputs`,
  file `vcs-inputs.xml`. `vcs.xml` is the deprecated location. (S:
  [`GitRememberedInputs.java`](https://github.com/JetBrains/intellij-community/blob/master/plugins/git4idea/backend/src/remote/GitRememberedInputs.java),
  [`DvcsRememberedInputs.java`](https://github.com/JetBrains/intellij-community/blob/master/platform/dvcs-impl/src/com/intellij/dvcs/DvcsRememberedInputs.java))
- **Known projects:** `recentProjects.xml` keeps the recent projects in the
  `additionalInfo` map, keyed by path. (S: `RecentProjectsManagerBase.kt`)
- **Worktrees folder:** not found.
- **Stability:** the config folder is documented. The file and key names come
  from source and have moved between versions (`ide.general.xml` to
  `ide.general.local.xml`, `vcs.xml` to `vcs-inputs.xml`). Each product and
  each version has its own folder.
- **Installed when:** a `<product><version>` folder with an `options` folder
  exists under `~/Library/Application Support/JetBrains`. (I.) On this Mac
  the `JetBrains` folder holds only `Rubymine/consentOptions`, with no
  `options` folder, so no XML file was observed. (O)

## Herdr

Herdr stores a worktrees folder as one key in a TOML file.

- **Settings file:** `~/.config/herdr/config.toml`. `XDG_CONFIG_HOME` moves
  the folder to `$XDG_CONFIG_HOME/herdr`, and `HERDR_CONFIG_PATH` names the
  file itself. (S:
  [`src/config/io.rs`](https://github.com/herdrdev/herdr/blob/v0.9.5/src/config/io.rs)
  `config_dir`, `config_path`, and
  [`src/config.rs`](https://github.com/herdrdev/herdr/blob/v0.9.5/src/config.rs)
  `CONFIG_PATH_ENV_VAR`)
- **Key:** `directory` in the `[worktrees]` table, default
  `"~/.herdr/worktrees"`. The config reference calls it the "Root directory
  under which Herdr creates <repo>/<branch-slug> checkouts". (D:
  [config reference](https://github.com/herdrdev/herdr/blob/v0.9.5/docs/next/website/src/data/config-reference.json).
  S:
  [`src/config/model.rs`](https://github.com/herdrdev/herdr/blob/v0.9.5/src/config/model.rs).
  O: `herdr --default-config`)
- **Layout:** `<directory>/<repo>/<branch-slug>`. `<repo>` is the folder name
  of the main repository. The slug lowercases the branch and turns `/` and
  spaces into `-`, so `worktree/brave-river` becomes `worktree-brave-river`.
  (D:
  [CLI reference](https://github.com/herdrdev/herdr/blob/v0.9.5/docs/next/website/src/content/docs/cli-reference.mdx).
  S:
  [`src/worktree.rs`](https://github.com/herdrdev/herdr/blob/v0.9.5/src/worktree.rs)
  `default_checkout_path`, `branch_to_path_slug`, and
  [`src/workspace/git/discovery.rs`](https://github.com/herdrdev/herdr/blob/v0.9.5/src/workspace/git/discovery.rs))
- **How the value resolves:** a leading `~` expands to the home folder. A
  relative value resolves against the server's current folder. (S:
  `worktree.rs`, `expand_tilde_absolute_path`)
- **One worktree elsewhere:** `herdr worktree create --path` places a single
  checkout outside the folder. (O: `herdr worktree create --help`)
- **Read it:** no command prints the folder. `herdr worktree list` lists the
  worktree workspaces. (O: `herdr --help`.) The socket API has no field for
  the folder. (S: no `worktree_directory` under `src/api`)
- **On this Mac:** `config.toml` has no `[worktrees]` table, so the default
  applies, and `~/.herdr/worktrees` doesn't exist. (O: herdr 0.9.5 at
  `/opt/homebrew/bin/herdr`)
- **App:** `~/Applications/Herdr.app` keeps its own files in
  `~/.config/herdr-app`. Its `settings.json` names no folder. (O)
- **Stability:** documented. The version is below 1.0.
- **Installed when:** `herdr` is on `PATH`, or `~/.config/herdr` exists. (O)

## RepoBar

RepoBar stores a repositories folder, which it calls the Local Projects
folder. It creates worktrees inside each repository.

- **Repositories folder:** `localProjects.rootPath`, a string. Release builds
  leave it unset, and debug builds default to `~/Projects`. (S:
  [`Sources/RepoBarCore/Settings/UserSettings.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBarCore/Settings/UserSettings.swift),
  `LocalProjectsSettings`.) **Preferences > Advanced > Local Projects** sets
  it. (D: [README](https://github.com/steipete/RepoBar/blob/main/README.md))
- **Clones:** checking out a repository from the menu clones it into
  `<rootPath>/<repo>`. (S:
  [`Sources/RepoBar/StatusBar/StatusBarMenuManager+Actions.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBar/StatusBar/StatusBarMenuManager+Actions.swift),
  `checkoutRepoFromMenu`)
- **Scan:** RepoBar finds repositories up to `localProjects.maxDepth` levels
  below the folder, default 4. It skips hidden folders and doesn't look inside
  a repository. (S:
  [`LocalProjectsService.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBarCore/LocalProjects/LocalProjectsService.swift)
  `findGitRepos`,
  [`Constants.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBarCore/Support/Constants.swift)
  `defaultMaxDepth`)
- **Worktrees:** a new worktree is suggested at
  `<repo>/<worktreeFolderName>/<branch>`, with `worktreeFolderName` default
  `.work`. The person can edit the path before it's created. (S:
  [`LocalGitMenuCoordinator.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBar/StatusBar/LocalGitMenuCoordinator.swift),
  `createLocalWorktree`)
- **Where it lives:** the user defaults domain `com.steipete.repobar`, key
  `com.steipete.repobar.settings`. The value is data holding a JSON object
  with `version` and `settings`, and the keys above sit under
  `settings.localProjects`. (S:
  [`SettingsStore.swift`](https://github.com/steipete/RepoBar/blob/main/Sources/RepoBarCore/Support/SettingsStore.swift).
  O: `~/Library/Preferences/com.steipete.repobar.plist`, version 3.) The same
  object holds `rootBookmarkData`, a security-scoped bookmark of the folder.
  (O)
- **Read it:** `repobar settings show` prints the line `Local root:`, and
  `--json` prints all settings. The app installs the `repobar` CLI from
  **Preferences > Advanced > CLI**. (D: README and
  [`docs/cli.md`](https://github.com/steipete/RepoBar/blob/main/docs/cli.md).
  S: `Sources/repobarcli/SettingsCommands.swift`)
- **On this Mac:** `rootPath` is `~/repositories`, `maxDepth` 4, and
  `worktreeFolderName` `.work`. No RepoBar app or `repobar` CLI is installed,
  but the preferences file and `~/Library/Application Support/RepoBar` remain.
  (O)
- **Stability:** the folder setting is documented. Its storage comes from
  source and carries a schema version.
- **Installed when:** an app with bundle identifier `com.steipete.repobar`
  exists, or the preferences file exists. (O)

## Kiro

Kiro is based on Code OSS, so it has VS Code's git settings. It adds no folder
of its own.

- **Base:** "Kiro is based on Code OSS". (D:
  [FAQ](https://kiro.dev/faq/))
- **Settings file:** `~/Library/Application Support/Kiro/User/settings.json`.
  Here it sets `git.*` keys such as `git.openRepositoryInParentFolders`, and
  no `git.defaultCloneDirectory`. (O)
- **Repositories folder:** `git.defaultCloneDirectory`, as in
  [VS Code](#vs-code). (I: from the Code OSS base and the `git.*` keys in the
  file. The Kiro app isn't installed here, so its bundled git extension wasn't
  read.)
- **Worktrees:** the docs index lists no page about worktrees or clones. (D:
  [kiro.dev/llms.txt](https://kiro.dev/llms.txt).) The inherited git extension
  places worktrees next to each repository, as VS Code does. (I)
- **`~/.kiro`:** holds global settings, login state, session history and agent
  data. `KIRO_HOME` moves it. It names no repositories or worktrees folder.
  (D: [Configuration](https://kiro.dev/docs/configuration/))
- **Installed when:** an app with bundle identifier `dev.kiro.desktop` exists,
  or `~/Library/Application Support/Kiro` exists. Here only the data folder
  and the preferences file remain. (O)

## GitHub Copilot CLI

Copilot CLI stores a path template for worktrees. Its default places each
worktree next to its repository.

- **Settings file:** `$COPILOT_HOME/settings.json`, JSON. `COPILOT_HOME`
  defaults to `~/.copilot`. A repository can set the same keys in
  `.github/copilot/settings.json` and `.github/copilot/settings.local.json`.
  (D: `copilot help config` and `copilot help environment`, version 1.0.124)
- **Key:** `worktreePathTemplate`, such as `~/src/worktrees/{repo}/{branch}`.
  The fields are `{repoPath}`, `{repo}` (the repository's folder name),
  `{branch}` (slashes nest), and `{branchSlug}` (slashes become dashes). When
  unset, worktrees go to `<repo>.worktrees/<branchSlug>`. (D: `copilot help
  config`)
- **Creating worktrees:** the `--worktree` option starts a session in a new
  worktree. (O: `copilot --help`)
- **Read it:** `copilot config --list` lists the settings. (D:
  `copilot help config`. O: it ran here)
- **Known projects:** `config.json`, JSON with comments, holds
  `trustedFolders`, and the CLI manages it. (D: same)
- **On this Mac:** `settings.json` sets no `worktreePathTemplate`. (O.)
  `~/.config/github-copilot` holds `apps.json` and `versions.json` from the
  editor plugins, with no folder. (O)
- **Stability:** documented in the CLI's own help.
- **Installed when:** `copilot` is on `PATH` (here `/opt/homebrew/bin/copilot`),
  or `~/.copilot` exists. (O)

## GitKraken CLI

The GitKraken CLI stores no folder. It keeps a list of known clones.

- **Clones:** `gk ws clone <name> <root-path>` takes the folder as an argument
  on each call. (O: `gk ws clone --help`, gk 3.1.78)
- **Work items:** `gk work start` creates branches across a workspace's
  repositories, and no worktrees. (O: `gk work start --help`.) `gk work` and
  `gk workspace` are deprecated as of 3.1.76. (D:
  [Work items](https://help.gitkraken.com/cli/gk-cli-work-items/))
- **Known projects:** `~/.gk/repoMapping.json` maps each remote URL or
  provider name to the `paths` of its local clones, 71 entries here.
  `~/.gk/localWorkspaces.json` and `~/.gk/cloudWorkspaces.json` are empty here.
  (O)
- **Settings:** `~/Library/Application Support/GitKrakenCLI/settings.json`
  names no folder. (O)
- **Installed when:** `~/.gk` or `~/Library/Application Support/GitKrakenCLI`
  exists. Here `gk` isn't on `PATH`, and the binary is
  `~/Library/Application Support/GitKrakenCLI/gk`. (O)

## Rex

Rex is a terminal multiplexer. It stores no folder and creates no worktrees.

- **Config:** `rex/init.lua` in `$XDG_CONFIG_HOME` or `~/.config`, Lua.
  `REX_CONFIG` names the file. It doesn't exist here. (O: `rex config --help`)
- **Folders:** `rex new --cwd` takes a working folder for each session. (O:
  `rex new --help`.) The docs index names no worktree or clone feature. (D:
  [Rex docs](https://www.superlogical.com/rex/docs))
- **Worktrees:** when it imports Herdr's keybindings, the app reports
  `new_worktree`, `open_worktree` and `remove_worktree` as an action that
  "manages Git worktrees, which Rex has no counterpart for". (O: strings in
  the app binary)
- **App preferences:** `~/Library/Preferences/com.superlogical.rex.plist`
  holds window, theme and server keys, and no folder. (O)
- **Installed when:** `/Applications/Rex Beta.app` exists, bundle identifier
  `com.superlogical.rex`, version 0.1.0. The CLI ships inside
  `~/Library/Application Support/com.superlogical.rex/RexServer` and isn't on
  `PATH` here. (O)

## Other tools that create worktrees

These tools were checked against their docs or source only. None is installed
on this Mac.

- **`gwq`:** worktrees folder `worktree.basedir` in
  `~/.config/gwq/config.toml` (TOML), default `~/worktrees`. A repository can
  set its own `basedir`. `gwq config get worktree.basedir` prints it. (D:
  [README](https://github.com/d-kuro/gwq/blob/main/README.md))
- **`gwq` layout:** `naming.template` defaults to
  `{{.Host}}/{{.Owner}}/{{.Repository}}/{{.Branch}}`, and `/` and `:` in the
  branch become `-`, so a worktree sits at
  `<basedir>/<host>/<owner>/<repo>/<branch>`, depth 4. Another template
  changes the depth: `{{.Repository}}/{{.Branch}}` gives 2. The config folder
  is always `~/.config/gwq`, and no environment variable moves it. A
  `.gwq.toml` in the current folder is merged on top. (D: README. S:
  [`internal/config/config.go`](https://github.com/d-kuro/gwq/blob/main/internal/config/config.go),
  [`internal/template/template.go`](https://github.com/d-kuro/gwq/blob/main/internal/template/template.go))
- **git-worktree-runner (`git gtr`):** worktrees folder `gtr.worktrees.dir`,
  read from a repository's `.gtrconfig`, then `git config --global`, then
  `git config --system`. It takes an absolute path, a path relative to the
  repository, or a `~` path. Default: `<repo-name>-worktrees`, a sibling of
  the repository. (D:
  [docs/configuration.md](https://github.com/coderabbitai/git-worktree-runner/blob/main/docs/configuration.md))
- **Claude Squad:** worktrees in `<config dir>/worktrees`, each named
  `<branch>_<timestamp>`, with no setting for the folder. The config is
  `~/.claude-squad/config.json`. (S:
  [`session/git/worktree.go`](https://github.com/smtg-ai/claude-squad/blob/main/session/git/worktree.go).
  D: [README](https://github.com/smtg-ai/claude-squad/blob/main/README.md))
- **OpenCode:** `worktree.directory` in `opencode.json` or `opencode.jsonc`,
  global or per project, sets the parent folder of new worktrees. A relative
  value resolves against the project's checkout, and `~/` against the home
  folder. (D: [Config](https://opencode.ai/docs/config).) The default when
  unset and the path of the global config file weren't verified.
- **Gemini CLI:** an experimental feature creates worktrees in
  `<repo>/.gemini/worktrees/<name>`. (D:
  [Git Worktrees](https://geminicli.com/docs/cli/git-worktrees))
- **Windsurf:** worktrees in `~/.windsurf/worktrees/<repo_name>`, each with a
  random name. On 2026-12-10 the Windsurf docs URL redirected to
  [docs.devin.ai/desktop/cascade](https://docs.devin.ai/desktop/cascade),
  which calls the product Devin Desktop. (D, O)
- **Vibe Kanban:** worktrees in `$TMPDIR/vibe-kanban/worktrees` on macOS, the
  system temp folder under `/var/folders`. **Settings > General > Workspace
  Directory** changes it, and worktrees then go to
  `<that folder>/.vibe-kanban-workspaces`. (D:
  [vibekanban.com/docs](https://www.vibekanban.com/docs/llms-full.txt).) The
  file that stores the setting wasn't found.

## Not verified

- T3 Code: the tables of `statev2.sqlite` that list the known projects.
- Orca: the exact folder shape that `nestWorkspaces` produces, and whether
  older versions used another file than `profile-state.db`.
- Conductor: the file and key of the default workspace location, the folder
  for a repository cloned from a URL, and the bundle identifier of the app.
- Codex app: whether the app writes **Worktree root** to `[desktop]` in
  `config.toml`. The source shows the CLI reading it there.
- Claude Desktop: the file and key of **Worktree location** for local
  sessions.
- Cursor: the Agents Window worktree root and its `<repo>/<name>` layout,
  which only forum posts name, and how to detect the app.
- GitHub Desktop: the local storage path on disk, the bundle identifier, and
  where the list of repositories lives.
- JetBrains IDEs: the XML files on a real install, and whether the IDEs have a
  worktrees folder.
- OpenCode: the default worktrees folder and the global config path.
- Vibe Kanban: the file that stores **Workspace Directory**.
- Kiro: its bundled git extension, which would confirm
  `git.defaultCloneDirectory`.
