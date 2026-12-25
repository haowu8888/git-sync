# gitsync: design

gitsync keeps a git repository in sync across two or more machines on the same
local network. It syncs both committed history and uncommitted work, with no
central server. Every machine runs the same program and talks to the others
using plain `git`, over gitsync's own encrypted connection between paired
machines (section 11) or over `ssh`.

Status: draft, 2026-10-17. Sections marked **Default** are choices made where
the design could go several ways; they are easy to revisit.

## 1. Big picture

```
 laptop                                desktop
 ┌────────────────────────┐            ┌────────────────────────┐
 │ working tree           │            │ working tree           │
 │   │ file watcher +     │            │   ▲ apply when safe    │
 │   ▼ polling fallback   │   mDNS     │   │                    │
 │ snapshot → refs/gitsync├──"I have──►│ fetch over TLS ◄───────┤
 │            /laptop/wip │   news"    │ (git fetch laptop ...) │
 └────────────────────────┘            └────────────────────────┘
```

Each machine runs `gitsync watch` (normally as a background service, section
9), which loops through four steps:

1. **Watch** the working tree for changes.
2. **Snapshot** uncommitted work into a hidden git commit under its own ref.
3. **Announce** on the LAN that it has something new.
4. **Fetch** from peers that announced something, then **apply** their changes
   locally when it is safe to do so.

**Default: pull-only.** A machine never writes into another machine's
repository. It only fetches *from* peers and changes its own copy. This means
a bug or a crash on one machine cannot corrupt another, and a peer only needs
read access to the repo.

## 2. Capturing uncommitted changes

Git can only move commits around, so uncommitted work is turned into a commit
that lives outside of the normal branches:

```
refs/gitsync/<machine-id>/wip      ← latest snapshot from this machine
```

How a snapshot is made, without touching the user's staging area or files:

1. Copy `.git/index` to a private temporary index (`.git/gitsync-index`). Copying
   keeps git's file-stat cache, so the next step is fast on big repos.
2. Run `git add -A` with `GIT_INDEX_FILE` pointing at the temporary index. This
   picks up modified, deleted and new files, and respects `.gitignore`.
3. `git write-tree` turns that index into a tree object.
4. If the tree and `HEAD` are the same as in the previous snapshot, stop:
   nothing changed.
5. Otherwise `git commit-tree` creates a snapshot commit, and `git update-ref`
   moves `refs/gitsync/<machine-id>/wip` to it (using compare-and-swap, so two
   snapshots racing cannot lose each other).

The snapshot commit's parents are:

- the previous snapshot (so snapshots form their own little history, which
  lets peers tell "newer" from "diverged" without trusting clocks), and
- the current `HEAD` (so fetching the snapshot also brings every commit it is
  based on).

The message carries trailers such as `gitsync-machine: laptop` and
`gitsync-branch: main`.

A snapshot taken right after taking in a peer's work (applying it, merging
it, or settling a conflict with it) has the peer's snapshot as one more
parent, and a `gitsync-merged: <commit>` trailer. So the snapshot graph
records whose work each machine already has (section 6).

`gitsync status` shows whether the working tree has changes not in a snapshot yet.

## 3. Watching for changes

- **OS watcher:** the `notify` crate uses inotify on Linux, FSEvents on macOS
  and ReadDirectoryChangesW on Windows. Events are debounced (default 1 s of
  quiet) so saving 20 files in a burst produces one snapshot.
- **Polling fallback:** every N seconds (default 30) a snapshot is attempted
  anyway. This catches what watchers miss: network drives, editors that swap
  files, a watcher that hit the OS limit, and commits made by other tools.
  Polling is cheap because step 4 above skips unchanged trees.
- Events inside `.git/` are ignored, so gitsync's own writes (objects, its
  refs, its private index) do not trigger itself. The exceptions are the
  user's own branch moves: `HEAD`, `refs/heads/` and `packed-refs`. A commit
  only touches `.git/`, and peers should hear about it at once, not at the
  next poll.
- Events that only touch ignored, uncommitted files (build output) are dropped
  after one `git check-ignore`. When git cannot tell, a snapshot is attempted.
- The poll timer counts from the last snapshot attempt, so a stream of
  dropped events cannot delay it.
- After a peer's state was found to need nothing, `watch` skips planning for
  that peer until a branch or a snapshot on either side changes. Local edits
  count, because they become a snapshot first.

### Cost of one sync

Starting `git` is the main cost (a few ms each, more on Windows), so one
operation asks each question once (`Git::remembering`):

- One `for-each-ref` reads HEAD, all branches and all snapshot records. The
  answer is dropped after gitsync changes a branch, and read again right before
  files are written and before HEAD moves, to notice what the user did meanwhile.
- A scan is `git add -A` and `git write-tree` on the private index. The
  corrections for submodules, file modes and locally ignored files only run
  when the difference to the last snapshot contains something they apply to.
- A snapshot is only recorded if HEAD and the branch were the same before and
  after the scan.
- Taking in a peer's work does not scan again before and after: files are only
  replaced while they still match the plan, and the result is the tree that was
  just written. The file events it causes lead to one more scan, which confirms it.

## 4. Finding peers on the LAN

**Default: mDNS / DNS-SD** (the same mechanism printers and AirPlay use), with
the `mdns-sd` crate, which is pure Rust and works on all three OSes.

- Each `gitsync watch` advertises a service `_gitsync._tcp.local.` per repo
  (instance `<machine>-<repo id>`, port = the gitsync transport's listener,
  or the ssh port) with TXT records:
  - `machine` = machine id
  - `repo` = repo id: the repo's first commit, so only peers with the same
    project match
  - `transport` = `gitsync` or `ssh` (missing, from older versions: ssh).
    Peers fetch the way the announcement says, so mixed setups work.
  - `key` (gitsync transport) = the machine's fingerprint, see section 11.
  - `user`, `path` (ssh only) = how to reach the repo over ssh. On Windows
    the path is in Git Bash form (`/c/Users/...`), since peers reach it
    through Git Bash (section 5). Both can be overridden in the config
    (`[advertise]`).
  - `gen` = a fingerprint of our branches and snapshot ref. It changes on every
    new snapshot, commit or branch update, and equal state gives an equal
    value, so a restart does not make peers fetch for nothing.
- `watch` re-announces whenever `gen` changes (after snapshots and applies).
  Peers browse for the service; a changed `gen` is the "I have news" signal
  and triggers a fetch right away. A peer that announces itself is otherwise
  only fetched every 5 minutes, as a safety net for lost UDP packets. On
  Ctrl+C, `watch` withdraws its announcement so peers forget it at once.
- After every local snapshot attempt, peers whose work is waiting (both
  changed, staged changes, ...) are re-checked against what was already
  fetched. Resolving on our side (dropping an edit, unstaging) then takes
  effect within seconds, even if the peer has nothing new to announce.
- The URL (`gitsync://<address>:<port>`, or ssh from the announcement's
  `user` and `path`) is built with the address mDNS resolved (IPv4 preferred, never loopback or link-local), not
  from anything the TXT record claims about addresses. A peer heard with only
  IPv6 is held back 1.5 s for its IPv4 address, and switches to IPv4 as soon
  as one arrives later.
- **IPv6 fallback:** mDNS sends each address family in its own packet, and
  some Wi-Fi networks lose the IPv4 one (measured: a Windows laptop on
  battery got only the IPv6 answer from Linux in 10 of 10 tries, while the
  other direction always got IPv4). Waiting longer does not help: the packet
  never arrives. The IPv6 address works for ssh just as well (the host key is
  checked by alias, not by address), so gitsync uses it and labels it
  "(IPv6)" in `discover` and the `watch` log.
- **Fallback / mix:** peers listed in the config are always used too, for
  networks that block multicast (some corporate Wi-Fi). Their URL wins over an
  announced one; they are polled every poll interval unless they announce.
  `discovery = "static"` turns mDNS off entirely.
- `gitsync fetch` (not listed in the help) listens for 2 seconds before
  fetching.

**Security:** mDNS is only used to *find* peers; all data moves over the
gitsync transport, which checks the key paired under the peer's name
(section 11), or over ssh. Announcements are untrusted: machine names must be
valid ref components and not ours, keys must be fingerprints, user names are
limited to `[A-Za-z0-9._-]` (no leading `-`), paths must be absolute without
control characters. For discovered ssh peers, ssh checks
the host key under a fixed name, `HostKeyAlias=gitsync-<peer>`, instead of
the IP address. So a peer whose IP changes (DHCP) needs no new trust, and a
fake announcement pointing somewhere else fails host key verification. The
first time, the user accepts the key by hand (the fetch error prints the
exact `ssh -o HostKeyAlias=...` command). This is skipped if the user set
their own `GIT_SSH_COMMAND` or `core.sshCommand`.

**Windows:** the Windows firewall lets `gitsync.exe` send announcements but not
receive them on a *Public* network until an inbound rule allows UDP 5353
(the built-in mDNS rule only covers Windows' own DNS service). The gitsync
transport also needs inbound TCP (section 11).

**Windows ssh server** (`transport = "ssh"`): peers fetch from a Windows machine through its ssh
server, which starts a shell for every fetch. If `sshd` runs inside the
user's desktop session (for example as a task with "Run only when user is
logged on"), each of those shells opens a console window for a moment, so
windows flash whenever the machine has news. Run `sshd` outside the desktop
session instead: the OpenSSH service, or a task set to "Run whether user is
logged on or not". For Azure AD work accounts, where the service and the
password-less variant ("Do not store password") fail to log on, a task that
stores the password works. gitsync's own git commands never open windows.

## 5. Shipping changes between machines

Plain `git fetch`, run as a child process: over the gitsync transport
(section 11, the default) or over ssh. The refspecs are the same for both.
Over ssh, for a peer `desktop`:

```
git fetch ssh://user@desktop.local/path/to/repo \
    +refs/heads/*:refs/gitsync-peers/desktop/heads/* \
    +refs/gitsync/desktop/*:refs/gitsync/desktop/*
```

- Peer branches land in a private namespace, never directly on the user's
  branches.
- Only the peer's *own* snapshots are fetched, so a peer can never overwrite
  our snapshot or relay a third machine's. This is why a peer's `name` in the
  config must equal that peer's `machine_id`; `gitsync fetch` warns when it
  finds no snapshot under that name.
- ssh runs with `BatchMode=yes` (never prompts) and connection/keepalive
  timeouts, unless the user configured their own `GIT_SSH_COMMAND` or
  `core.sshCommand`. FETCH_HEAD is not written, so the user's own
  `git fetch`/`git pull` state is left alone.
- `gitsync watch` fetches static peers every poll interval on a separate
  thread, so an unreachable peer never delays snapshots.
- Without ssh (the default): section 11 moves the same `git fetch` over
  gitsync's own TLS connection, with machines paired once by a short code.
- **Default: use the system `git` binary** (and `ssh`) instead of a git
  library. Over ssh this reuses the user's existing ssh keys, `~/.ssh/config`
  and agent, and either way it behaves exactly like the git the user already
  knows. With `transport = "ssh"`, every machine runs an ssh server (Windows
  10+ ships OpenSSH Server as an optional feature; macOS has "Remote Login").

## 6. Applying peer changes and handling conflicts

The rule: **never destroy unsynced local work.** When in doubt, keep both sides
and tell the user.

**Branches (committed history):**

- If the local branch is an ancestor of the peer's branch: fast-forward it. If
  it is the checked-out branch, this normally happens as part of applying the
  peer's snapshot (below); otherwise only when nothing at all is uncommitted.
- Branches that exist only on the peer are not created locally; they stay
  under `refs/gitsync-peers/<peer>/heads/`.
- If the peer's branch is an ancestor of ours: nothing to do (they will fetch
  from us).
- If they diverged: do not merge automatically. Keep the peer's version at
  `refs/gitsync-peers/<peer>/heads/<branch>` and report it in `gitsync status`.
  **Default:** no auto-merge of history, because merge commits the user did not
  ask for are confusing and hard to undo.
- Exception, for the checked-out branch: one side **rewrote** its commits (amend,
  rebase, squash). A machine that was once on the other's current commit, on this
  branch, left it on its own, and the other has no commit it never saw. So the
  other follows (as part of applying or merging the snapshot; the old commits stay
  in its reflog). The heads recorded in each machine's own snapshots (first
  parents) answer this without clocks. If both or neither were on the other's
  commit, nobody follows. A plain `reset` to an older commit is not followed
  either: it looks the same as a machine that has not caught up yet.

**Uncommitted work (snapshots):** a snapshot holds a *state*: the commit HEAD
pointed to plus the whole working tree. To decide whether a peer's state is
newer than ours, gitsync looks at the snapshot graph, which needs no clocks:
every snapshot taken after taking in a peer's work links that peer's snapshot
(section 2).

| Situation                                                    | Action                              |
|--------------------------------------------------------------|-------------------------------------|
| our state equals the peer's                                  | in sync; remember it as the base    |
| the peer's snapshot is an ancestor of ours                   | ours is newer; peers will fetch it  |
| our snapshot is an ancestor of the peer's, and we did not change anything since | peer is newer: apply its state |
| neither, but our state equals the last base                  | peer is newer: apply its state      |
| neither, and the peer's state equals the last base           | ours is newer                       |
| neither                                                      | both changed: merge (below)         |

The checks run top to bottom, so when both readings are possible local work
wins. The base (`refs/gitsync-state/<peer>/base`, a namespace peers never
fetch) is the last state both machines had; before the first sync, a clean
checkout of our HEAD counts as the base. A state the user typed but that was
not snapshotted yet still counts as a local change.

Ancestry, not equal contents, is what counts in the graph: going back to an
earlier state (undoing an edit) is a new change that peers take over, even
though some machine had those exact files before.

Applying moves the working tree from our state to theirs with
`git read-tree -m -u` on a private index: only files that differ are written,
and git refuses to overwrite a file the user changed since the decision, or
an untracked file in the way. If the peer's state is based on a newer commit
of the same branch, the branch is fast-forwarded too (`update-ref` with
compare-and-swap, so the reflog shows `gitsync: apply <peer>`) and the
staging area is pointed at the new commit. gitsync snapshots before and after
applying, so every state stays recoverable from the snapshot history.

Applying waits (and says why in `gitsync status`) while a git operation is in
progress (`index.lock`, merge, rebase, cherry-pick, revert, bisect) or while
something is staged, so gitsync never rewrites the user's staging area.

**Both changed: merge.** `git merge-tree --write-tree` does a 3-way merge of
our state and the peer's in memory. The base is their common ancestor in the
snapshot graph, or the recorded base when that is newer (two machines that
reached the same files on their own are not linked in the graph). Only
working trees are merged; if the two HEADs are on the same branch and one is
ahead of the other, the result is based on the newer one. Diverged commits
are never merged; after a rewrite, the result is based on the rewritten
commits (see Branches above).

- **Clean merge:** the result is written to the working tree exactly like an
  apply (same safety checks), and the snapshot taken after it links the
  peer's snapshot. The peer then finds its own work inside ours and simply
  takes the result, so a merge happens once, not on both sides. If both
  sides merge at the same moment, they produce the same files and end up in
  sync. A merge that comes out identical to the peer's state (the peer
  already merged our work, maybe through a third machine) is reported as an
  apply.
- **Conflict** (both changed the same lines, or one deleted a file the other
  changed): nothing is touched on either side, and `gitsync status`, the
  `watch` log and `gitsync resolve` list the files. The user settles it on
  any one machine:
  - `gitsync resolve --take <peer>`: the peer's version of the conflicting
    lines (and of whole files where one side deleted).
  - `gitsync resolve --keep-mine [peer]`: ours. To combine both by hand,
    edit the files first, then keep mine.

  Either way, the changes only one side made are kept (`merge-tree -X ours`
  / `-X theirs`, then the chosen side's version of any file still in
  conflict). The result links the peer's snapshot like any merge, so the
  other machines take it over without a new conflict. Nothing is lost: the
  overruled version stays in its machine's snapshot history.

**Different checked-out branches: follow the switch.** The checked-out branch is
part of the state, so the table above also decides who switched: when the peer
is on another branch and our state (branch included) is unchanged, its snapshot
is applied and we check out its branch. The branch is created at the peer's
commit if we do not have it, or fast-forwarded to it. The branch we leave does
not move.

The snapshot is only stored, and `gitsync status` says why, when:

- we have changes the peer does not (including: both switched);
- the machines were never in sync, so nobody "switched": put both on the same
  branch once;
- the peer's HEAD is detached (for example during a rebase), or ours is;
- our branch of that name has commits the peer's does not, or it is checked out
  in another worktree;
- `follow_branch = false` is set.

**Networks without multicast (Tailscale, other VPNs).** mDNS does not cross
them, so pairing also stores the other machine's IP (`host` in
`trusted_peers.toml`), and:

- the listener's port defaults to one derived from the repo id (20000 to 29999),
  so both machines know it without configuration;
- an address announced over mDNS is preferred; the stored one is used when the
  peer is not announced, or its announced address does not answer;
- mDNS cannot carry the news either, so when our branches or snapshot change we
  connect and send `gitsync/1 changed <repo id>`; the peer then fetches as usual.
  The poll timer remains as a safety net.

## 7. Configuration

Everything gitsync keeps per user is in `~/.gitsync/` (`GITSYNC_CONFIG_DIR`
overrides it): `identity.key` and `trusted_peers.toml` (section 11), `logs/`
(section 9), and one config file per repo, `repos/<folder>-<hash of the
path>.toml`. `gitsync status` prints its path. Moving the repo changes the name,
so move the file along. Locks and private index files stay in `.git/`.

```toml
machine_id = "laptop"         # default: hostname
poll_interval_secs = 30
debounce_ms = 1000
follow_branch = true          # switch branches when a peer does (section 6)
discovery = "mdns"            # or "static"
transport = "gitsync"         # default; or "ssh" (section 11)

[serve]                       # optional, transport = "gitsync" only
port = 7431                   # default: derived from the repo id

[advertise]                   # optional, ssh only: how peers reach this machine
user = "rafael"               # default: current user
path = "/home/rafael/code/myproj"  # default: the repo folder
port = 22

[[peers]]                     # optional static peers
name = "desktop"
url = "ssh://rafael@192.168.1.20/home/rafael/code/myproj"

[[peers]]                     # a static peer on the gitsync transport
name = "server"
url = "gitsync://192.168.1.30:7431"
```

## 8. Crates

| Crate                     | Why                                                    |
|---------------------------|--------------------------------------------------------|
| `clap`                    | Command line parsing (`gitsync watch`, `snapshot` ...) |
| `notify`, `notify-debouncer-full` | Cross-platform file watching with debouncing   |
| `mdns-sd`                 | Peer discovery, pure Rust, no system daemon needed     |
| `ctrlc`                   | Withdraw the mDNS announcement on Ctrl+C or SIGTERM    |
| `serde`, `toml`           | Config file                                            |
| `anyhow`                  | Simple error handling with context messages            |
| `tracing`, `tracing-subscriber` | Logging                                          |
| `gethostname`             | Default machine id                                     |
| `rustls`, `rustls-webpki`, `rcgen` | TLS (ring backend) and the machine's certificate (gitsync transport) |
| `spake2`, `hmac`, `sha2`  | Pairing by code, fingerprints                          |
| `tempfile` (tests)        | Throwaway repos in tests                               |

Not used, on purpose: an async runtime (tokio). The daemon does a few things at
a human pace, so plain threads and channels are simpler to read, which matters
while learning Rust. `git2`/`gix` may replace some `git` calls later for speed.

## 9. Running in the background

`gitsync start` sets up one background service per machine, named
`gitsync`, that starts at login, and starts it now, or replaces it when an older version runs. It runs `gitsync daemon`
(`src/daemon.rs`), which runs one `gitsync watch` for each enabled folder in
`~/.gitsync/folders.toml`, starts it again 10 s after it stops, and picks up
changes to that file, and to a repo's config file, within a second. Up to 0.4 each repo had its own service,
`gitsync-<folder>-<hash>`; `start` and `link` remove those.

**Stopping.** The daemon stops a watch by closing its stdin (`--until-stdin-closes`),
so a watch also ends when its daemon dies. The watch first takes the repo lock
`.git/gitsync-work.lock`, which every snapshot, apply and `resolve` holds, so it
never leaves files and index half updated. The daemon itself stops on SIGTERM or
when `~/.gitsync/gitsync-daemon.stop` appears (Windows has no SIGTERM). If the index
could not follow HEAD, `.git/gitsync-reset` records it and the next sync finishes it.

**Folder permission.** macOS asks the user before a background program may read
Desktop, Documents or Downloads, and again after every update, because it identifies an
unsigned program by its content. Reading blocks until the user answers, so the daemon
first reads each folder on its own thread (`access.rs`) and lists the folders it is
waiting for in `~/.gitsync/gitsync-daemon.waiting`, which `status` and `start` read.

**Ignored files.** An apply never replaces a file that is ignored here. Files that
only local rules ignore (global excludes, `.git/info/exclude`) are each side's own:
our snapshots keep repeating the peer's version of them (leaving them out would delete
them there, and our edits are not sent), and an apply leaves ours alone if it differs.
Once such a file is committed this no longer works, so the apply stops with a message;
the same goes for files that the shared `.gitignore` ignores. A path that a peer starts
to ignore in `.gitignore` leaves the snapshots but stays on disk.

**Submodules.** Snapshots record submodules as HEAD has them, never as checked out,
because an apply does not move a submodule's own checkout: recording it would undo the
peer's change, back and forth forever. Nested repos that are not committed are left out.

**Git LFS.** `git fetch` only brings pointers. If the content of a file is not in
`.git/lfs/objects`, the apply sets `GIT_LFS_SKIP_SMUDGE`, because git deletes the old
file before the filter fails. Any file lost to a failed apply is put back, or the next
snapshot would delete it on the peer too.

**Numbers.** Each folder in `folders.toml` has an `id`, shown by `gitsync list`,
that stays the same when other folders are removed. `start`, `stop`, `remove`,
`link` and `unlink` take it in place of the current folder.

**Linked folders.** `gitsync link [id] [machine] <path>` records which folder on
the other machine belongs to this one, on both sides, and enables both.
`start`, `stop` and `remove` then change this folder and ask the linked machines
to do the same (`--local`: only this one). The daemon takes these requests on
TCP port 7432 (`src/control.rs`), over the same TLS, keys and `allow_hosts`
checks as fetching. A peer can only act on folders linked with it, and can
only link a folder whose root commit it names, so it cannot use this to read
a repo it does not have. `remote_control = false` in `config.toml` turns it off.

Each OS uses its own tool for the service:

| OS      | Service                                   | Log                                    | Restarts after a crash |
|---------|-------------------------------------------|----------------------------------------|------------------------|
| Linux, systemd | user unit in `~/.config/systemd/user/` | the journal: `journalctl --user-unit <name>` | systemd, after 10 s |
| Linux, OpenRC  | user service in `~/.config/rc/init.d/`, in the `default` runlevel | `~/.gitsync/logs/<name>.log` | supervise-daemon, after 10 s |
| Linux, runit   | `~/.local/share/gitsync/runit/<name>/`, linked into `~/service/` | `~/.gitsync/logs/<name>.log` | runsv, after 10 s (its `finish` script waits) |
| macOS   | launchd agent in `~/Library/LaunchAgents/` | `~/.gitsync/logs/<name>.log`   | launchd, after 10 s    |
| Windows | Task Scheduler task, started at logon     | `%USERPROFILE%\.gitsync\logs\<name>.log` | not the daemon itself; it restarts its watches |

- The service runs the gitsync program that installed it, in the repo's
  folder, with the `PATH` of the shell it was installed from (Linux and
  macOS), so it finds the same `git` and `ssh`. Settings still come from
  the config file. After installing a new gitsync, `gitsync start`
  sees that the running daemon has another version and replaces it.
- **One watch per repo:** `watch` holds a lock (`.git/gitsync-watch.lock`)
  and refuses to start a second time, since two would announce the same
  machine on the LAN. The OS releases the lock when the process ends,
  however it ends.
- **Stopping:** systemd, OpenRC, runit and launchd send SIGTERM, which
  `watch` handles like Ctrl+C: it withdraws its mDNS announcement first.
- **Which Linux init system:** the one running: systemd if
  `/run/systemd/system` exists, else OpenRC if `/run/openrc` does, else
  runit if `/run/runit` does (or the first process is `openrc-init` or
  `runit`). Anything else gets an error suggesting a startup script.
- **Each needs root once, which `install` prints when it is missing:**
  - systemd: user services run while the user is logged in. On a machine
    nobody logs in to (a Raspberry Pi, a server), `sudo loginctl
    enable-linger <user>` makes them start at boot.
  - OpenRC (0.60 or newer, the first with user services): they run in the
    user's OpenRC session, started at login by `openrc-user-pam`, or at
    boot by `/etc/init.d/user.<user>` (package `openrc-user`; it needs
    `XDG_RUNTIME_DIR` set by the user's login). gitsync looks for the
    session in `$XDG_RUNTIME_DIR/openrc`, or `/run/user/<uid>/openrc`
    when that is not set, as in some ssh sessions.
  - runit has no user services of its own: as on Void Linux, root runs a
    `runsvdir` for the user over `~/service` (or `$SVDIR`), which starts at
    boot. `install` prints the four commands that set it up. runit restarts
    a service a second after it stops; the `finish` script makes that 10 s
    after a failure.
- **Windows:** the task runs through `conhost --headless`, so no console
  window appears, and is allowed to start and keep running on battery.
  Task Scheduler only restarts a task that fails to *start*, so the
  daemon is what starts a `watch` again. `service uninstall` ends the daemon
  and its watches. Windows cannot replace a running program, so stop the
  service before installing a new gitsync, then run `install` again.
- **macOS:** `launchctl bootout` returns before the process has ended, and the
  same name cannot be started until then, so gitsync waits for it.

### Updating

`gitsync update` (`src/update.rs`) downloads `latest.toml` from the CDN: a
signature line, then the signed manifest (version, and a path and SHA-256 per
platform). It installs a file only if the Ed25519 signature matches the public
key built into the program, the version is newer, the checksum matches and the
file runs. So a changed file on the server or CDN is refused. The running
program is replaced by a rename (with `sudo install` if the folder needs root;
on Windows the old one is first renamed to `.old`), then the new program runs
`service install` to restart the daemon.

The daemon checks once a day and records the version for `status` and `info`;
it never installs by itself. The pipeline sets the version at build time
(`GITSYNC_VERSION`: major.minor from `Cargo.toml` plus the build number),
signs with a key kept only in the pipeline, and uploads the manifest last.
`scripts/test-update.sh` runs a real update with a real service.

## 10. Build plan

1. ✅ Snapshot of uncommitted work to `refs/gitsync/<id>/wip` + `watch` loop.
2. ✅ Config file and `gitsync status`.
3. ✅ Fetch from static peers over ssh.
4. ✅ Apply peer snapshots and fast-forward branches (with the safety rules).
5. ✅ mDNS discovery and `gen` announcements.
6. ✅ Merging when both changed, conflict handling and `gitsync resolve`.
7. ✅ Run as a background service (systemd user unit, launchd agent, Windows task;
   later also OpenRC and runit user services).
8. ✅ Sync without ssh: the gitsync transport (section 11), now the default.
   1. ✅ Machine identity, `gitsync info`, `gitsync pair`, `unpair`, `trust`.
   2. ✅ Listener in `watch` and `ext::` fetch for `gitsync://` peers; tests
      that sync two repos on localhost end to end (no ssh server needed, so
      they can run in CI).
   3. ✅ mDNS fields, `discover` and `status` for paired and unpaired peers.

## 11. Syncing without ssh: the gitsync transport

ssh works, but it is the hardest part of setting gitsync up: every machine
needs an ssh server, an OS account for each peer, keys in `authorized_keys`, a
first connection by hand to accept each host key, and on Windows Git Bash
paths, firewall rules and console windows. The gitsync transport is a second
way to move the same data, with the same security and much less setup. It
is the default; `transport = "ssh"` stays available and unchanged.

**The idea.** `git fetch` over ssh is really two programs talking through a
pipe: `git fetch` on our side and `git upload-pack` on the peer, with ssh
providing an encrypted, authenticated pipe. gitsync can provide that pipe
itself, with TLS, and git does not notice the difference. Everything after the
fetch (section 6) stays the same.

```
 laptop (fetching)                              desktop (serving)
 git fetch "ext::gitsync connect ..."           gitsync watch (listener)
   │ git protocol on stdin/stdout                 ▲
   ▼                                              │ TLS 1.3, both sides
 gitsync connect ──────── TCP, TLS 1.3 ──────────►┤ show pinned keys
                                                  ▼
                                         git upload-pack <this repo>
```

### Machine identity

On first use, gitsync creates a key pair for the machine (Ed25519), stored
per user, not per repo. Only the private key is stored (`identity.key`); the
self-signed certificate TLS needs is made from it each time, since peers pin
the key, not the certificate. `GITSYNC_CONFIG_DIR` overrides the folder
(tests use it to play several machines):

| OS      | Where                                          |
|---------|------------------------------------------------|
| Linux, macOS | `~/.gitsync/identity.key` (mode 0600)     |
| Windows | `%USERPROFILE%\.gitsync\identity.key`           |

The machine's **fingerprint** is a hash (SHA-256) of its public key
(SubjectPublicKeyInfo), in base32, shown in groups of four such as
`7Q4K-M2XD-...`. `gitsync info` prints it. The private key
never leaves the machine.

### Pairing: trusting a peer, once

Two machines trust each other after a one-time pairing, like pairing a
Bluetooth device:

1. On the desktop: `gitsync pair`. It prints a code such as `482-913` and
   waits (at most 2 minutes).
2. On the laptop: `gitsync pair 482-913`. It finds the desktop over mDNS
   (service `_gitsync-pair._tcp.local.`, announced only while it waits), or
   `--host <address:port>` where multicast is blocked (the desktop prints it).
3. Both print the other machine's name and fingerprint, and remember it.

Under the hood: the two machines open a TLS connection without checking
certificates yet, then run **SPAKE2** (the `spake2` crate), a
password-authenticated key exchange, with the code as the password. SPAKE2
only succeeds if both sides typed the same code, and an eavesdropper learns
nothing about the code. Each side then sends a confirmation (an HMAC under the
SPAKE2 key) over both certificate fingerprints *as that side saw them*. A
machine in the middle would have swapped the certificates, so the
fingerprints would differ and pairing fails. The confirmations also cover
both machine names and are labelled by role, so one cannot be reflected
back. The code is single-use and one wrong guess ends the attempt, so an
attacker gets one guess in a million.

The name a machine pairs under is its `machine_id` in the repo where `pair`
runs (or the hostname). It must be the name it uses in every repo synced
over the gitsync transport.

The trust list (`trusted_peers.toml` next to the identity) maps each peer's
fingerprint to its machine id. `gitsync unpair <machine>` removes one (for a
lost laptop, unpair it on the others). `gitsync trust <machine>
<fingerprint>` adds one by hand, for scripted setups.

**Pairing is per pair of machines.** Three machines need three pairings
(laptop-desktop, laptop-server, desktop-server). Letting a machine introduce
its peers to a new one is possible later, but is left out on purpose: every
trust decision stays explicit.

### Serving

Each `gitsync watch` with `transport = "gitsync"` opens a TCP listener for its
repo, on IPv6 and IPv4 (one `[::]` socket takes both on Linux and macOS, but
only IPv6 on Windows, so IPv4 gets its own socket on the same port there).
The port is picked by the OS and announced over mDNS; set `[serve] port` to
fix it (for static peers or firewall rules). For every connection:

1. TLS 1.3 with `rustls`. Both sides must show a certificate whose key is in
   the trust list. There is no certificate authority and no host name, so a
   peer whose IP changes needs no new trust (like `HostKeyAlias` today).
2. The client sends one request line: `gitsync/1 upload-pack <repo id>`. The
   repo id must be this repo's, so a stale port never serves the wrong repo.
   The server answers `ok`, or `error <reason>`, which the client shows, so
   "wrong repo" is not just a dropped connection.
3. The server runs `git upload-pack --strict <repo>` and pipes the TLS stream
   to it. With `-c uploadpack.hideRefs=refs/gitsync-peers` and
   `-c uploadpack.hideRefs=refs/gitsync-state`, what we fetched from others
   and our sync bookkeeping are not offered.

Only `upload-pack` is ever started: never `receive-pack`, never a shell. So a
paired peer can **read this repo, and nothing else**. With ssh, the same peer
holds a key that opens a full shell on the machine.

The listener uses plain threads, as the rest of gitsync (`rustls` works
without an async runtime): one thread per connection, at most 8 at once, with
a 10 s limit for the handshake. Connections from unknown keys are dropped
before git is started, and logged once per key with a hint to pair.

**Allowed addresses.** `allow_hosts` in `~/.gitsync/config.toml` (all repos of
this machine) lists the IPs that may connect; empty means any. It is read for
every connection, and a broken file refuses everyone. Other sources are
dropped before TLS. A proxy that owns the Tailscale address (such as Surge)
forwards connections from loopback, which hides the real source; for those the
paired key tells which machine it is, and its recorded `host` must be listed.

### Fetching

Peers on the gitsync transport have URLs like `gitsync://desktop` (found over
mDNS) or `gitsync://192.168.1.20:7431` (static). gitsync turns them into git's
built-in `ext::` transport, which runs a command and talks the git protocol
over its stdin and stdout:

```
git -c protocol.ext.allow=always fetch \
    "ext::<path to gitsync> connect desktop 192.168.1.20:7431 <repo id> %S" \
    +refs/heads/*:refs/gitsync-peers/desktop/heads/* \
    +refs/gitsync/desktop/*:refs/gitsync/desktop/*
```

`gitsync connect` opens the TLS connection, checks that the server's key is
the one paired under the name `desktop`, sends the request line and copies
bytes both ways. git does not pass `GIT_PROTOCOL` to `ext::` commands, so
this uses git protocol v0, which is all a fetch of a few refs needs. `ext::` is allowed only for this one command, so it stays
off for the user's own `git` commands. (Spaces in the path to gitsync are
written `% `, as `ext::` requires.)

Everything else in section 5 holds: same refspecs, only the peer's own
snapshots, no FETCH_HEAD, never prompts.

### Discovery

mDNS stays as in section 4. With the gitsync transport the announcement
carries:

- `transport` = `gitsync` (or `ssh`), and the service port = the listener's
  port.
- `key` = the machine's fingerprint, as a hint only. Trust always comes from
  the TLS handshake against the trust list.
- No `user` or `path`: they are not needed, so the repo's location on disk is
  no longer broadcast on the LAN.

A peer that announces a name must present the key paired under that name. A
paired machine therefore cannot pose as another paired machine and slip its
own work in under that machine's snapshot ref.

`gitsync status` marks peers that are not paired yet ("run `gitsync pair`")
and shows which transport each peer uses.

### ssh and gitsync transport side by side

|                         | ssh                                    | gitsync transport                 |
|-------------------------|----------------------------------------|-----------------------------------|
| Encryption              | yes                                    | yes (TLS 1.3)                     |
| Peer proves who it is   | host key, accepted by hand the first time | key pinned at pairing          |
| We prove who we are     | key in the peer's `authorized_keys`    | key pinned at pairing             |
| What a peer can do      | anything the account can (shell)       | read this one repo                |
| Setup per machine       | ssh server, account, keys              | nothing                           |
| Setup per pair          | copy keys, accept host keys both ways  | `gitsync pair` once               |
| Network                 | TCP 22 in                              | one TCP port in (fixed or announced) |
| Windows extras          | OpenSSH Server, Git Bash paths, no console windows | none                  |

New risk: gitsync now accepts connections from the network. That is limited
by `rustls` (memory-safe), by dropping unknown keys before anything else runs,
and by the connection and time limits above.

**Default: `transport = "gitsync"`**, with ssh kept as an option. Existing
setups switch when they update: each pair of machines has to run `gitsync
pair` once, and until then `watch` logs that the peer is not paired. Peers
still announcing ssh (older versions, or `transport = "ssh"`) are fetched
over ssh as before.

**Windows:** the firewall needs one inbound TCP rule for `gitsync.exe` (like
the UDP 5353 rule, section 4). `gitsync start` prints the
`netsh` command, since adding a rule needs an administrator.
