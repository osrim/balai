# Where developer tools store repository and worktree folders

Research for OSR-703, gathered on 2026-12-10. This page lists, for each
developer tool, whether it stores a repositories folder, a worktrees folder, or
a list of known projects, and where balai can read it on macOS. It states facts
and recommends nothing.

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
| Codex app | No | Yes | `~/.codex/.codex-global-state.json` for known projects. Worktree root key not found | JSON | `electron-saved-workspace-roots`, `local-projects` | `$CODEX_HOME/worktrees`, so `~/.codex/worktrees` | Default documented, state file undocumented |
| Codex CLI | No | No | `~/.codex/config.toml` | TOML | `[projects."<path>"]` | None | Documented |
| Claude Code | No | Yes, per repository | `~/.claude/settings.json`, `~/.claude.json` | JSON | `worktree.location` (Desktop SSH sessions only), `projects` | `<repo>/.claude/worktrees/<name>` | Documented |
| Claude Desktop | No | Yes | Not found (app data in `~/Library/Application Support/Claude`) | Not found | Not found | `<project-root>/.claude/worktrees/` | Default documented, setting storage undocumented |
| Cursor | No | Yes, fixed | None | None | None | `~/.cursor/worktrees` (forum answer), `~/.grok/worktrees/<repo>/<name>` for the terminal UI (docs) | Path not in the official docs |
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

The Codex app has a worktrees folder. The CLI has neither folder. Both keep a
list of known projects.

- **Worktrees folder:** the app creates managed worktrees under
  `$CODEX_HOME/worktrees` by default. **Settings > Worktrees > Worktree root**
  changes it. (D:
  [Worktrees](https://developers.openai.com/codex/app/worktrees))
- **`CODEX_HOME`:** defaults to `~/.codex`. (D:
  [Advanced config](https://developers.openai.com/codex/config-advanced))
- **Where the worktree root is stored:** not found. The docs name no file, and
  this Mac never changed the setting.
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
- **Installed when:** `codex` is on `PATH` (codex-cli 0.174.0 here), or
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
  (O: the folder exists here. Its contents weren't read.)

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

## Other tools that create worktrees

These tools were checked against their docs or source only. None is installed
on this Mac.

- **`gwq`:** worktrees folder `worktree.basedir` in
  `~/.config/gwq/config.toml` (TOML), default `~/worktrees`. A repository can
  set its own `basedir`. `gwq config get worktree.basedir` prints it. (D:
  [README](https://github.com/d-kuro/gwq/blob/main/README.md))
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
- Codex app: the file and key of **Worktree root**.
- Claude Desktop: the file and key of **Worktree location** for local
  sessions.
- Cursor: the Agents Window worktree root, which only a forum answer names,
  and how to detect the app.
- GitHub Desktop: the local storage path on disk, the bundle identifier, and
  where the list of repositories lives.
- JetBrains IDEs: the XML files on a real install, and whether the IDEs have a
  worktrees folder.
- OpenCode: the default worktrees folder and the global config path.
- Vibe Kanban: the file that stores **Workspace Directory**.
- Tools seen on this Mac and not investigated: Rex, Herdr, Kiro, RepoBar,
  GitKraken CLI, and GitHub Copilot CLI.
