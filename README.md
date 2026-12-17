# phrase-ferry

**Send files and folders with one shared phrase, directly over your LAN or through your own relay, with end-to-end encryption and resumable transfers.**

Example direct-LAN transcript (progress is abbreviated with `...`; the seven secret words are masked with `[seven words masked]`; `<M>` is the same 64-character manifest SHA-256 printed by both ends):

**Terminal A — send**

```text
$ phrase-ferry send ./demo --listen 192.168.1.20:7448
Scanning ...
Share this one-time phrase privately.
d/192.168.1.20:7448/4b1d9a7c2e6f8031/[seven words masked]
...
Mode: direct
Root: "demo"
Files: 3
Directories: 2
Bytes: 12582912
Send to the paired receiver? [y/N] y
...
Complete files=3 dirs=2 bytes=12582912 resumed=0 transferred=12582912 sha256=<M>
```

**Terminal B — receive**

```text
$ phrase-ferry receive -o ./inbox
Phrase: [hidden input]
...
Mode: direct
Root: "demo"
Files: 3
Directories: 2
Bytes: 12582912
Destination: "/home/alex/inbox/demo"
Resume: no
Accept transfer? [y/N] y
...
Complete files=3 dirs=2 bytes=12582912 resumed=0 transferred=12582912 sha256=<M>
```

- **Direct TCP:** the sender listens and the receiver dials in. Without `--listen`, the sender binds `127.0.0.1:0` only. Use `--listen <reachable-IPv4>:<port>` for another machine on the LAN.
- **Self-hosted relay:** both peers connect outbound to a relay you control. The sender uses `--relay <IPv4>:<port>`; the receiver still needs only the phrase.

Both peers need phrase-ferry. It is not compatible with croc clients or relays.

**One-line install (Linux x86_64).** This requires `$HOME/.local/bin` on `PATH`; the command creates the directory, extracts only `phrase-ferry` there, and checks that it is executable:

```bash
mkdir -p "$HOME/.local/bin" && curl -fsSL https://github.com/chunmiao233/phrase-ferry/releases/download/v0.1.0/phrase-ferry-0.1.0-x86_64-unknown-linux-gnu.tar.gz | tar -xz -C "$HOME/.local/bin" phrase-ferry && test -x "$HOME/.local/bin/phrase-ferry"
```

## 中文简介

phrase-ferry 用 Rust 编写，用一句一次性短语在两台机器之间传文件和文件夹：发送方运行 `send` 得到一句短语，接收方运行 `receive` 输入同一句即可配对，不需要账号、不注册、没有我方云服务。默认局域网 TCP 直连；跨网络时用自己搭的中继（`relay` 子命令），中继只按房间号双向转发加密流，不落盘、不解密。配对用 SPAKE2 口令认证密钥交换（短语即口令，七个随机英文词、77 位熵），传输全程 ChaCha20-Poly1305 端到端加密；支持断点续传（中断后换新短语、加 `--resume` 只补没传完的部分）、逐文件 SHA-256 校验、整批原子提交、永不覆盖已有文件。它是 croc 思路的独立 Rust 重写，使用自有 PFV1 协议，与 croc 客户端及其中继不互通。

## Install from GitHub Releases

Release page: <https://github.com/chunmiao233/phrase-ferry/releases>

The first release is `0.1.0`. Ordinary users do not need Rust, croc, or a separate relay package. Download the archive and `SHA256SUMS`, verify the checksum, extract the archive, and run the included executable.

| System | Release asset |
| --- | --- |
| Linux x86_64 | `phrase-ferry-0.1.0-x86_64-unknown-linux-gnu.tar.gz` |
| macOS Apple Silicon | `phrase-ferry-0.1.0-aarch64-apple-darwin.tar.gz` |
| Windows x64 | `phrase-ferry-0.1.0-x86_64-pc-windows-msvc.zip` |

`SHA256SUMS` contains three lines sorted by archive filename, each with a 64-character lowercase SHA-256 digest, two spaces, and the filename.

**Linux**

```bash
sha256sum phrase-ferry-0.1.0-x86_64-unknown-linux-gnu.tar.gz
```

Compare the digest with the matching line in `SHA256SUMS`. Then:

```bash
mkdir -p phrase-ferry-0.1.0
tar -xzf phrase-ferry-0.1.0-x86_64-unknown-linux-gnu.tar.gz -C phrase-ferry-0.1.0
./phrase-ferry-0.1.0/phrase-ferry --version
```

The archive preserves the executable bit. Move or link `phrase-ferry` into any directory on `PATH` if you want to run it by name.

**macOS Apple Silicon**

```bash
shasum -a 256 phrase-ferry-0.1.0-aarch64-apple-darwin.tar.gz
```

Compare the digest with `SHA256SUMS`. Then:

```bash
mkdir -p phrase-ferry-0.1.0
tar -xzf phrase-ferry-0.1.0-aarch64-apple-darwin.tar.gz -C phrase-ferry-0.1.0
./phrase-ferry-0.1.0/phrase-ferry --version
```

**Windows x64**

```powershell
(Get-FileHash .\phrase-ferry-0.1.0-x86_64-pc-windows-msvc.zip -Algorithm SHA256).Hash.ToLower()
```

Compare the result with `SHA256SUMS`. Then:

```powershell
Expand-Archive -LiteralPath .\phrase-ferry-0.1.0-x86_64-pc-windows-msvc.zip -DestinationPath .\phrase-ferry-0.1.0
.\phrase-ferry-0.1.0\phrase-ferry.exe --version
```

Each archive root contains exactly the platform executable, `README.md`, `LICENSE`, and `THIRD_PARTY_NOTICES.md`. There is no installer or runtime-library installation step.

Release packages are built and smoke-tested on native runners for Linux x86_64 (Ubuntu 22.04, glibc 2.35 baseline), macOS 14 arm64 (Apple Silicon), and Windows Server 2022 x64 (MSVC static CRT). Other architectures and operating systems are not published in this release.

## Command line

```text
phrase-ferry send <PATH> [--listen <IP:PORT> | --relay <IP:PORT>] [-y] [--quiet]
phrase-ferry receive [-o <DIR>] [--resume] [-y [--phrase-stdin]] [--quiet]
phrase-ferry relay [--listen <IP:PORT>]
phrase-ferry [-h | --help | -V | --version]
```

Options are scoped to their subcommand. phrase-ferry does not read configuration files or environment variables to supply arguments. `PATH` must name exactly one local regular file or directory; use `--` before a path beginning with `-`. Shell globs are not expanded by the program, and pipes are not accepted as source input.

The output conventions are deliberate:

- When the sender is ready, its stdout is exactly one complete phrase line. Failures before readiness produce no stdout.
- Receiver stdout is always empty.
- Relay stdout is exactly one `LISTEN <IP:PORT>` line after binding.
- Progress, prompts, summaries, warnings, and errors go to stderr.
- `--quiet` suppresses only periodic progress. The phrase, summaries, confirmation prompts, final result, and errors remain visible.
- Displayed paths use JSON string escaping; control characters are not printed raw.

## Quick start

### Loopback, same machine

On the first terminal:

```bash
phrase-ferry send ./demo
```

By default, the sender binds `127.0.0.1:0`. The operating system selects a port, the actual bound address is put into the phrase, and stdout prints that one phrase line. Copy the complete phrase privately to the second terminal.

On the second terminal:

```bash
phrase-ferry receive -o ./inbox
```

Paste the whole phrase when prompted. The receiver reads the phrase without echo. Both sides show their summaries and ask for confirmation unless `-y` was supplied.

To accept local confirmation prompts automatically while keeping the transfer authenticated:

```bash
phrase-ferry send ./demo -y
phrase-ferry receive --phrase-stdin -y -o ./inbox
```

`-y` only skips the local confirmation on that invocation. The receiver still must supply the phrase, and authentication, path checks, hashing, and commit checks are never skipped.

### Two LAN machines

On machine A, choose a local IPv4 address reachable from machine B:

```bash
phrase-ferry send ./source --listen 192.168.1.20:7448
```

Allow inbound TCP port 7448 on the host firewall if necessary. If you use `--listen 192.168.1.20:0`, the OS chooses the port and the printed phrase contains the actual port.

Machine B still runs only:

```bash
phrase-ferry receive -o ./inbox
```

Paste the phrase received from A. No address is entered on B. Default send listening is loopback only; there is no interface auto-detection, hostname lookup, broadcast discovery, UPnP, NAT traversal, or fallback path.

### Cross-network transfer through your own relay

Run the relay on a machine reachable from both peers:

```bash
phrase-ferry relay --listen 0.0.0.0:7447
```

`0.0.0.0` is accepted only for relay listening. The relay prints one line such as `LISTEN 0.0.0.0:7447`. Restrict access to that port and host according to your network policy.

The sender connects to the relay using its reachable IPv4 address:

```bash
phrase-ferry send ./source --relay 203.0.113.10:7447
```

Once the relay registers the sender, the sender prints a phrase beginning with `r/`. The receiver needs no relay address:

```bash
phrase-ferry receive -o ./inbox
```

The relay pairs connections by the random room in the header and then forwards bytes bidirectionally. It does not decrypt, inspect, cache, or write transferred files to disk. It does not record the phrase, room, filenames, or contents. A relay can still observe endpoints, connection timing, frame lengths, and traffic volume, and it can delay or terminate a connection. A self-hosted relay is not a public service; access control and availability are the deployer's responsibility.

### Automation with phrase stdin

`--phrase-stdin` reads one phrase line from stdin. It must be paired with `-y`. Keep the phrase in a process pipe or an unexported shell variable, never in exported environment variables, command-line arguments, or logs:

```bash
read -r -s phrase
printf '%s\n' "$phrase" | phrase-ferry receive --phrase-stdin -y -o ./inbox
unset phrase
```

A secret manager can write directly to the receiver instead:

```bash
secret-tool lookup service phrase-ferry | phrase-ferry receive --phrase-stdin -y -o ./inbox
```

The phrase line may end in LF or CRLF or be terminated by EOF. The phrase itself must contain no leading or trailing whitespace, and must be at most 256 ASCII bytes excluding the line ending. Empty input, EOF with no content, extra whitespace, malformed routing, or a word outside the English word list is rejected. Phrases cannot be supplied as positional arguments or command-line options.

## Confirmation and refusal

Without `-y`, both peers display a summary before any transfer is authorized:

- The sender shows mode, root name, file count, directory count, and total bytes, then prompts `Send to the paired receiver? [y/N] `.
- The receiver first validates the manifest and destination safety, then shows mode, root name, file count, directory count, total bytes, the complete final path, and whether this is a resume, then prompts `Accept transfer? [y/N] `.

After trimming the line ending and surrounding ASCII whitespace, only `y` or `yes` in any letter case is consent. Anything else, including an empty line or EOF, declines. The declining side sends an encrypted DECLINE and both sides exit 6 (`E_DECLINED`). A sender declining never sends the manifest, so the receiver cannot see the root name. A receiver declining does not create staging or write file bodies.

When confirmation is required, both stdin and stderr must be terminals. Redirected stdin never implies consent; missing terminal conditions produce `E_TTY` and exit 2. `--phrase-stdin` is rejected unless `-y` is present. One sender run attempts one pairing only: after refusal, authentication failure, disconnect, or completion, the sender exits. Any retry generates a fresh phrase.

## Resume and cleanup

An interrupted receive leaves a private staging batch in the selected output directory:

```text
.phrase-ferry-<64-lowercase-hex-manifest-digest>.part/
  manifest.json
  payload/
```

The staging area is local plaintext, not encrypted at rest. On Unix its directory is created with mode 0700 and its files with mode 0600; on Windows it inherits the private ACL of the output directory. The manifest file is held under an exclusive file lock until commit or exit.

After an interruption, start the sender again. It generates a new phrase, but the manifest digest `M` remains the same if the source has not changed. On the receiver, use the same `-o` directory and explicitly add `--resume`:

```bash
phrase-ferry receive --resume -o ./inbox
```

Without `--resume`, finding the matching partial batch is an error (`E_PARTIAL`, exit 7); it is not silently restarted or deleted. With `--resume`, the receiver accepts only a complete, valid batch whose `M` and manifest bytes match. A missing, damaged, extra, or mismatching batch produces `E_RESUME`. It never substitutes a different batch and never falls back to a fresh transfer.

For each file, the receiver keeps only complete 256 KiB blocks from an incomplete tail. It hashes the retained prefix, and the sender independently re-hashes the same source prefix. Only after a matching START is the incomplete tail truncated and writing resumed. Already complete files are still verified and re-hashed; resume saves network bytes, not local verification. A source change after scanning produces `E_CHANGED`, and changed source content normally produces a different `M`, so an old batch cannot be resumed.

There is no automatic cleanup command for old batches. Before deleting anything manually, confirm that no phrase-ferry process is using that output directory. Remove only the specific verified stale directory, never unknown files or the final target:

```bash
ls -la ./inbox
rm -rf ./inbox/.phrase-ferry-<unchanged-64-hex-digest>.part
```

On successful commit, the program releases the lock and removes the batch manifest and now-empty staging directory. If that cleanup fails, it prints `W_CLEANUP` and still reports the transfer as successful and sends the receipt.

The `Complete` line reports `resumed=<prefix_bytes> transferred=<new_data_bytes>`. Their sum equals the total file bytes. Control frames, encryption tags, and framing overhead are not counted.

## Phrase and security model

A phrase has this fixed form:

```text
<mode>/<IPv4>:<port>/<room>/<w1>-<w2>-<w3>-<w4>-<w5>-<w6>-<w7>
```

- `d` is a directly reachable sender endpoint; `r` is a relay endpoint.
- `<IPv4>:<port>` must be canonical dotted-decimal IPv4 and a decimal port. Leading zeroes, port 0 inside a phrase, domains, IPv6, URLs, multicast, and broadcast addresses are rejected. The whole phrase is parsed and validated before any network connection.
- `<room>` is 8 independent random bytes encoded as 16 lowercase hexadecimal characters.
- The seven words are independently selected from the 2048-word English `bip39` list using uniform 11-bit indices, giving 77 bits of secret entropy. Words may repeat. Only the word list is borrowed; this is not a BIP39 mnemonic, has no mnemonic checksum, and must never be treated as a cryptocurrency wallet recovery phrase.

The address and room are public routing data, not secret entropy. The seven words are the PAKE secret. The room is generated independently and is never derived from the words. A fresh phrase and room are generated for every sender attempt using the operating-system CSPRNG. If random generation fails, the program stops with `E_RANDOM`.

Share the complete phrase only through a private channel, and verify the address before pasting it. Anyone who obtains the phrase can pair. Do not reuse a phrase, put a real phrase in shell history, CI logs, screenshots, bug reports, or test reports, and never paste a wallet seed phrase into any prompt. phrase-ferry only asks for its own generated one-time phrase.

After room pairing, both peers use SPAKE2 with the Ed25519 group and domain-separated identity bytes, derive separate sender-to-receiver and receiver-to-sender HKDF-SHA256 keys, and exchange authenticated CONFIRM frames before any manifest or data. Every post-handshake frame is ChaCha20-Poly1305 encrypted and authenticated with a direction-specific sequence number. Wrong valid words, wrong roles, bad confirmation tags, or a broken handshake produce `E_AUTH` and a generic `Pairing failed` message. An authentication failure after pairing is `E_INTEGRITY` and immediately closes the stream before trusting the frame.

The security boundaries are important:

- PAKE proves possession of the phrase to the peer. It does not prove a real-world identity and does not protect against someone who already knows the phrase.
- AEAD protects manifest fields, paths, hashes, decisions, and file contents in transit. It does not hide endpoint addresses, room values, frame lengths, traffic volume, or timing.
- The relay can observe connection metadata and traffic shape, and can delay or abort connections. It cannot decrypt the encrypted file stream, and it does not receive plaintext files.
- The sender and receiver terminals, the selected output directory, and the local filesystem are trusted. Staging contains plaintext until commit. phrase-ferry is not disk encryption and provides no anonymity.
- The implementation has not been presented as security-audited. Do not treat it as suitable for high-assurance environments without an independent review.

## Files, paths, and commit rules

The source root name is the final normal component of the source path. Filesystem roots and bare `.` or `..` are rejected. Directories are traversed recursively, including the root itself, hidden entries, zero-byte files, and empty directories. Symbolic links, Windows reparse points and junctions, devices, FIFOs, sockets, and unreadable entries fail the whole batch. Ordinary hard links are treated as separate files and copied independently. Permissions, timestamps, owners, sparse layout, extended attributes, and link relationships are not preserved.

The manifest is compact UTF-8 JSON with no BOM, trailing newline, unknown fields, or duplicate fields. Entries are sorted by full relative-path UTF-8 bytes and include the root name. The manifest digest `M` is the SHA-256 of the exact manifest bytes; it contains no session ID, absolute path, timestamp, or address.

Both ends reject unsafe names, including non-UTF-8 names, empty components, absolute paths, drive prefixes, UNC paths, dot segments, backslashes, control and bidirectional display control characters, `< > : " | ? *`, trailing spaces or dots, Windows device names (case-insensitively, with or without an extension, including `CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, and superscript forms), and roots beginning with `.phrase-ferry-`. Names are compared for collisions using per-component NFC followed by Unicode lowercase and NFC; duplicate, case-equivalent, or canonically equivalent names are rejected. A file cannot occupy a parent directory path.

The receiver's `-o` directory must already exist and be a trusted, writable local directory controlled by the current user. The final destination is fixed as `DIR/<source-root-name>`. Transfer never merges into, overwrites, or automatically renames an existing target. An existing file, directory, dangling link, or other item at the final path produces `E_EXISTS`, even if it is empty.

Staging creation is exclusive and occurs only after the receiver confirms. Existing matching staging gives `E_PARTIAL`; an unsafe or colliding name gives `E_PATH`. The receiver creates the manifest first, syncs it, then creates the required directory tree. It checks component types and containment at every level, rejects links and special files in the output or staging tree, and requires staging regular files to have a single link. Creation uses exclusive operations. If a competing entry appears between preflight and creation, or during the atomic final rename, the operation fails rather than overwriting it. The output directory should still be controlled by the user; protection against a malicious local process that can arbitrarily rewrite the directory is not claimed.

After all files are verified, the receiver rechecks the complete payload tree against the manifest, closes payload handles, and commits by one same-filesystem no-replace rename of `payload` to the final root. On Linux and macOS this uses a no-replace rename primitive; on Windows it uses `MoveFileW`. Cross-volume moves are rejected. There is no check-then-overwrite fallback. Before commit failure, no final root is created and any pre-existing target remains untouched. Once commit succeeds, it is durable even if the receipt is subsequently lost.

## Relay operation and limits

The relay is a user-operated TCP service with these hard limits:

- At most 16 simultaneous rooms, including waiting and active transfer rooms.
- At most 16 additional connections that have not finished reading a pairing header.
- At most 64 KiB of buffered data per direction, using backpressure rather than unbounded buffering.
- No file caching, decryption, content logging, or filename logging.
- A waiting sender room expires after 300 seconds. Once paired, a room is cleaned when both directions finish, or after 330 seconds with no bytes in either direction.
- A rejected or unknown room affects only that connection. The listener keeps serving new pairs after a room ends or a single connection fails. Only startup or listener-level failure terminates the relay with an error.

The relay status bytes distinguish registered, paired, no such room, busy/duplicate/over-capacity, and bad PFV1 header. A late connection cannot replace the original endpoint in an already paired room. Half-close EOF is propagated normally; abnormal disconnects tear down both directions and release the room and sockets.

## Timeouts and transfer limits

Unless stated otherwise, monotonic time is used:

- TCP dial and pairing-header exchange: 10 seconds each.
- Waiting for the peer after publishing a phrase: 300 seconds.
- Key agreement plus both confirmations after pairing: 15 seconds.
- Business phase with no valid send or receive activity: 300 seconds.
- Relay room inactivity: 330 seconds combined across directions.
- Awaiting local human confirmation: 300 seconds. The peer waiting for that confirmation gets a 10-second transfer allowance.
- During long local verification or pre-commit checks, the busy side sends encrypted BUSY frames at most 30 seconds apart. An authorized peer accepts BUSY only for the corresponding verification phase.

There is no total transfer-duration limit. Timeouts are checked on the monotonic clock and cannot be extended indefinitely by sending partial frames or a few stray bytes.

Transfer limits:

- 1 to 10,000 manifest entries, including the root entry.
- Manifest size at most 8 MiB.
- Path depth at most 64 components, each component at most 240 UTF-8 bytes, and the full relative path at most 1024 UTF-8 bytes.
- One file up to 1 TiB; total batch size up to 1 TiB.
- File data is read, hashed, written, and verified in 256 KiB chunks. Whole files are never loaded into memory and declared lengths are not preallocated as memory.
- At most one file is in flight at a time; files are not transferred concurrently.

## Lost receipt and failure handling

After every file has been committed, the receiver sends encrypted COMMITTED with the manifest digest `M`. The sender succeeds only after receiving and validating that complete frame.

If the receiver commits successfully but the connection fails before the sender receives COMMITTED, the sender exits 4 (`E_UNCONFIRMED`) and instructs you to verify the destination. The receiver's final files remain committed. Do not blindly rerun into the same target: the existing final path will be rejected with `E_EXISTS`. Check the destination and its hashes first.

During the business phase, the sender or receiver sends an encrypted ABORT with a numeric exit code on local failure when the connection still permits it. Receiving a valid ABORT ends with `E_PEER` and the peer's numeric exit code. The peer never sends a local pathname or operating-system error string.

## Exit codes and diagnostics

Errors use the stable format `error[E_CODE] <English message>`. Error paths are escaped when displayed. Phrase parsing errors are sanitized and never echo the rejected phrase, including rejected words or surrounding input. Panic backtraces are not printed to users.

| Exit code | Stable error codes | Meaning |
| --- | --- | --- |
| 0 | — | Help, version, or successful transfer |
| 2 | `E_USAGE`, `E_PHRASE`, `E_TTY` | Invalid arguments, malformed phrase or non-word-list word, missing terminal or invalid stdin/confirmation conditions |
| 3 | `E_INPUT`, `E_LIMIT`, `E_CHANGED` | Missing, unreadable, or unsupported source; a size/count/path limit exceeded; source changed during transfer |
| 4 | `E_NET`, `E_TIMEOUT`, `E_ROOM`, `E_BUSY`, `E_UNCONFIRMED` | Bind/dial/transfer disconnect, timeout, relay status 03, room busy/status 04 or staging lock busy, or no valid receipt after FINISH |
| 5 | `E_AUTH` | PAKE or two-way key confirmation failed, including a valid word-list phrase with one wrong word |
| 6 | `E_DECLINED` | Either side declined confirmation |
| 7 | `E_PATH`, `E_EXISTS`, `E_PARTIAL`, `E_RESUME` | Unsafe path or name collision, existing final target, leftover staging batch, or resume mismatch |
| 8 | `E_PROTOCOL`, `E_INTEGRITY` | Non-PFV1 input/status 05, invalid frame/state/field, or post-authentication tag/content-digest failure |
| 9 | `E_IO` | Local output, staging, write, sync, lock-support, or commit I/O failure |
| 10 | `E_RANDOM`, `E_INTERNAL` | Operating-system random source failure or unexpected internal failure |
| Peer's code | `E_PEER` | A valid ABORT was received; phrase-ferry exits with the numeric code carried by that peer |

`W_CLEANUP` is a warning printed after a successful commit when only post-commit staging cleanup failed. Operating-system forced termination and Ctrl+C follow platform signal behavior and do not promise one of the numeric codes above; an interrupted receive can be resumed later. A relay connection error affects only its room; only relay startup or listener failure uses the process exit table.

## Current limitations

- Only the independent PFV1 protocol is implemented. There is no croc protocol, croc short-code, croc relay, or public relay compatibility.
- There is no cloud service, account, directory, public discovery, external IP lookup, UDP broadcast, UDP hole punching, UPnP, automatic relay fallback, or background service.
- Only explicit dotted-decimal IPv4 endpoints are supported. Hostnames, IPv6, multicast, broadcast, and URL forms are rejected.
- There is no compression, archive packing, messaging, clipboard integration, group send, or automatic reconnection.
- The program does not follow links or preserve source metadata, and it refuses special filesystem objects.
- Existing final targets are never replaced or merged, and old staging batches are never cleaned automatically.
- The 0.1.0 release publishes Linux x86_64, macOS Apple Silicon, and Windows x64 builds only.

## License and notices

See `LICENSE` and `THIRD_PARTY_NOTICES.md` in the repository or release archive for licensing and third-party notices.
