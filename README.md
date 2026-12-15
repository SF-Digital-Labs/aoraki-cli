# Aoraki CLI

Ship code to the Aoraki cloud from your terminal — by hand or by agent. One command pushes your commit to a server, runs its build-and-deploy pipeline, streams the logs back, and reports the deploy to the Aoraki console.

```
aoraki deploy staging      # push HEAD → box builds → k3s rolls out, logs stream live
aoraki logs staging -f     # follow app logs
aoraki status staging      # deployed sha vs local HEAD, pod readiness
```

Full product spec: `infrastructure/aoraki-cli-spec.md` in the manifest-internal-docs repo. Transport decision (direct git push to the box): ADR 006 in the same repo.

## How it works

- Each app on each box gets a bare git repo at `/data/git/<app>.git` with a post-receive hook (installed by `aoraki link`).
- `aoraki deploy` force-pushes the exact SHA over SSH; the hook checks it out (detached) into `/data/repos/<app>` and runs the app's existing `k8s/scripts/build-and-deploy*.sh` — deploy logic stays in the app repo, not in this binary.
- Build output streams back through the push. The build runs under `nohup` server-side, so a dropped connection never kills a deploy.
- SSH uses `ControlMaster` multiplexing: one handshake per session, every later command reuses the socket. Your `~/.ssh/config` works unchanged.
- Deploy history is recorded on the box (`/data/logs/aoraki-deploys/<app>.jsonl`, source of truth) and mirrored to Aoraki's `POST /api/deploys` (best-effort, queued locally when unreachable).
- GitHub is untouched: it stays your collaboration remote; `ucn`/`dcn` on the boxes remain the manual fallback.

## Install

One-liner (macOS Apple Silicon/Intel, Linux x64 — grabs the latest release):

```bash
curl -fsSL https://cli.aoraki.cloud/install.sh | sh
```

Or via Homebrew:

```bash
brew install sf-digital-labs/tap/aoraki
```

Both install `aoraki` and `aok`, the same program by a shorter name
(`aok wp plugin list` = `aoraki wp plugin list`); hints name whichever you
typed. On Windows the release zip has `aok.cmd` beside `aoraki.exe`. With
`cargo install`, add the short name yourself:
`ln -s "$(which aoraki)" ~/.cargo/bin/aok`.

Update later with `aoraki update` — it upgrades the way you installed
(Homebrew or the install script; `--check` only checks). About once a
day the CLI checks for a newer release and, if there is one, says so in
one line after the command finishes. It stays quiet in scripts and CI
(stderr not a terminal, or `CI` set); `AORAKI_NO_UPDATE_CHECK=1` turns
it off.

Or download a binary from [Releases](https://github.com/SF-Digital-Labs/aoraki-cli/releases),
or build from source:

```bash
cargo build --release
cp target/release/aoraki /usr/local/bin/    # or anywhere on PATH
```

Docs & landing page: [sf-digital-labs.github.io/aoraki-cli](https://sf-digital-labs.github.io/aoraki-cli) (interim — product domain TBD, ADR 011)
(served from `docs/` via GitHub Pages; releases are built by
`.github/workflows/release.yml` on version tags).

## Setup

1. Add a `aoraki.toml` to your app repo root (see `examples/aoraki.toml`). In a monorepo, put one in each app's directory — the CLI walks upward from wherever you run it.
2. Run `aoraki login --url <aoraki-api-url>` — opens the console's CLI tokens page; paste a token and it lands in `~/.config/aoraki/config.toml` (0600). Tokens die after 90 days unused; any CLI call restarts the clock.
3. Run `aoraki link` — creates the bare repos + hooks on every configured server (idempotent; re-run any time to repair/upgrade hooks).
4. Run `aoraki doctor` — verifies the whole chain: SSH, hook version, workdir, docker, kubectl, disk, Aoraki remotes.
5. `aoraki deploy <env>`.

Server addresses not in `~/.ssh/config` and a default environment also live in the global config (see `examples/global-config.toml`).

## Remotes: several Aoraki consoles from one machine

Each console you deploy through is a named *remote* — company cloud, personal cloud, staging console:

A remote is an org identity (org @ console), so remotes are *named after
the org*: log in without a name and the CLI names the remote from the org
behind your key (SarsonDigital → `sarsondigital`).

```bash
aoraki login                        # mainnet; new remote auto-named after your org
aoraki login sarson-testnet --url https://testnet.aoraki.cloud/api/v1
aoraki whoami                       # remotes + who each key maps to; → marks the default
aoraki default sarson-testnet           # re-point the default ([defaults].remote)
aoraki rename prod sarsondigital    # migrate an old name (env pins in aoraki.toml too)
aoraki logout sarson-testnet        # forget the local token (revoke in the console too)
```

```toml
# ~/.config/aoraki/config.toml (written by `aoraki login`)
[remotes.company]
api_url = "https://aoraki.cloud/api/v1"
token = "cli_…"

[remotes.personal]
api_url = "https://aoraki.example.dev/api/v1"
token = "cli_…"

[defaults]
remote = "company"                    # used when an environment doesn't pin one
```

Deploy events go to one remote per environment: `remote = "…"` in an
environment's section of `aoraki.toml`, else `[defaults].remote`, else the
sole configured remote. **Pin the org, not a local name** — aoraki.toml is
committed, and remote names are machine-local aliases. Hand-write the org
name (`remote = "SarsonDigital"`) or the console URL; when the CLI itself
rewrites pins it uses the org's immutable id (`remote = "org_…"`, which
survives even org renames — accepted anywhere a name is). All of these
resolve on every machine holding a key for that org, whatever the remote
is named there locally. Local
names still work; `aoraki whoami` records each remote's org (self-healing
for configs from before this existed). A stale pin never breaks a deploy —
the deploy runs and the CLI prints a note that the event wasn't reported.

## Environments: lease (default) vs direct vs gateway

An environment with **no `server`** is a **lease environment** — the
default customer path: `aoraki deploy` builds the repo's Dockerfile
locally, pushes to the platform registry, and runs it as a Manifest
lease via the console (create, then blue-green image updates). The port
comes from the Dockerfile's `EXPOSE` (`port =` overrides). First-boot
env can come from an uncommitted `.aoraki.env`; ongoing env lives in the
console's env groups. Minimal customer config:

```toml
[app]
name = "myapp"

[environments.production]
branch = "main"
remote = "MyOrg"          # org name — or omit with a single remote
```

After the first cloud deploy the CLI **pins ids** into `aoraki.toml` —
commit them so teammates and CI deploy the same thing:

```toml
[environments.production]
branch = "main"
deployment = "dpl_c8v4n2hw6t" # this environment's deployment (or gpu_…)
app = "app_k3m9x2pq7d"        # its app in the console (its env vars)
```

Each environment is its own app. Deploys update exactly the pinned
deployment (a new one joins the pinned app), so renaming either in the
console changes nothing here — a name is for finding, never for pointing
at something. Two environments can't pin the same deployment. A config without
pins (from before 0.6.0) finds its live deployment by name one last time
and pins it. An ended pinned deployment is replaced by a new one (and the
pin updated).

`server = "…"` makes it a **direct** environment (internal SSH push to a
box); `transport = "gateway"` builds server-side from GitHub (ADR 008).

## Commands

| Command | Purpose |
|---|---|
| `aoraki login [remote] [--url …]` | Connect to an Aoraki console (paste-a-token; mainnet unless --url) |
| `aoraki logout [remote]` | Forget the stored token |
| `aoraki rename <old> <new>` | Rename a remote (names follow the org) |
| `aoraki whoami [remote] [--default <r>]` | Remotes + who each key maps to; → the default; `--default` re-points it |
| `aoraki default [remote]` | Show the remotes and → the default, or switch it (`aoraki default prod`) |
| `aoraki update [--check]` | Update the CLI the way it was installed (Homebrew, install script; source builds get instructions) |
| `aoraki link` | Set up bare repos + deploy hooks on the boxes (idempotent) |
| `aoraki deploy [env] [--ref <commit>]` | Push and deploy; production envs require typed confirmation |
| `aoraki logs [env] [-f] [--since 1h] [--previous]` | App logs from the pods |
| `aoraki status [env]` | Deployed sha vs local HEAD, pod readiness |
| `aoraki deploys [env]` | Recent deploy history from the box-local log |
| `aoraki run [env] -- <cmd>` | One-off pod with the deployed image (migrations, shells) |
| `aoraki restart [env]` | Rolling restart without a build |
| `aoraki open [env]` | Open the env's URL |
| `aoraki doctor [env]` | Preflight the whole deploy chain |
| `aoraki config [env]` | Configmap/secret key names (never values) |

Only committed code deploys — there is deliberately no way to push an uncommitted working tree. Everything running on a box is traceable to a commit.

## WordPress sites: WP-CLI

On a WordPress site on Sites, `aoraki` speaks WP-CLI and the `wp` is
optional. `@target` is the first word: a name, an id (`@wst_…`, for
scripts), `@all`, or `@client:<label>`.

```
aoraki @shop plugin list            # same as: aoraki wp @shop plugin list
aoraki @shop db export - > shop.sql # exit 255 if the connection drops
aoraki @all core version            # every site, 4 at a time
aoraki @shop shell                  # interactive: wp shell, db cli, --prompt
aoraki @shop terminal               # a shell on the site
```

The server backs the site up before destructive commands (`--no-backup`
skips it) and refuses the few that would break a managed site. Exact
`core update` / `plugin update --all` / `theme update --all` run the
site's Update All (smoke check + automatic rollback). `--no-stdin` keeps
a loop's input away from the command. A container app has no plugins
and says so. Full guide: https://cli.aoraki.cloud/docs/wp-cli

### A site's own words

`staging`, `rules`, `security`, `settings` and `purge` are aoraki's on a
WordPress site (`wp @shop …` still reaches WP-CLI). `@shop/staging` targets
the site's staging copy.

```
aok @shop staging create [--package mini] [--domain stage.shop.com] [--yes]
aok @shop staging push [--files|--database] [--confirm-changes N] [--delete-after] [--yes]
aok @shop staging refresh | park | unpark | delete
aok @shop/staging wp plugin list    # any command, on the staging copy
aok @shop rules                     # list; rules add redirect /old /new --code 301
aok @shop rules import [--apply]    # the .htaccess report; --apply stores it
aok @shop security set xmlrpc on    # security lists the switches
aok @shop settings gate on|off|show|rotate
aok @shop settings web-server nginx # with the .htaccess report first; lines nginx can't carry over need --accept-untranslated
aok @shop purge [/path …] [--no-cloudflare]
```

A database push over production's changes since the copy needs
`--confirm-changes` with the number `push` prints, so a script can't push
over orders nobody has seen.

## Not yet implemented (v1 roadmap)

- `aoraki rollback`
- `aoraki login` device flow (paste-a-token is the v1)
- `aoraki init` provisioning — new apps still follow playbook § 12
