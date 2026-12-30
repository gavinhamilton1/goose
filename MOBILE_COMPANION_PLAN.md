# Gosling: a mobile companion for goose

<img src="ui/mobile/assets/gosling.svg" alt="Gosling logo" width="120">

Status: proposal, 2026-12-28, based on `develop` at `250d77def`. Prototypes of the relay, the laptop side, a Remote access page in Desktop and small iPhone and Android apps that share Desktop's chats exist (section 8); the rest is not built.

**Goal:** Gosling, an iOS and Android app that controls goose running on your laptop or PC from anywhere, bridged by Cloudflare Workers, with security as the first constraint. It is planned as a **public release**, run as a hosted service.

## 1. Summary

- **Most of the control surface already exists.** Goose Desktop is a UI over a local Rust server (`goose serve`) that speaks the Agent Client Protocol (ACP). The phone can be a second client of that server.
- **The bridge is a blind relay.** Laptop and phone both dial out to a Cloudflare Durable Object, which joins the two connections. A second TLS 1.3 session runs *inside* them, end to end, so Cloudflare sees ciphertext and metadata only. No inbound ports are opened.
- **A paired phone is equivalent to shell access.** Keys live in phone hardware, the laptop makes every authorization decision, and dangerous actions need a fresh biometric signature.
- **Accounts never grant access to a laptop.** They control use of the relay. Only pairing, approved on the laptop, lets a phone in, so a breached account or support desk cannot run commands (section 7).
- **Gosling is a messaging client, not a remote desktop.** It sends requests to goose and shows the replies; it never shows or controls the computer's screen. Describe it that way in store listings and review notes (section 7.6).
- **Three backend changes must come before the app** (section 3). The most important: today, if the client that sent a prompt disconnects, goose cancels the run. A phone going to sleep would kill your work.

## 2. What goose does today

goose is a general-purpose local AI agent. It chats, runs shell commands, edits files, uses MCP extensions, runs local or hosted models, and executes saved recipes on schedules.

```
Electron windows (React) --WebSocket/TLS, 127.0.0.1--> goose serve (Rust) --> agent, tools, models, SQLite
```

| Area | Finding | Consequence |
|---|---|---|
| Control API | Standard ACP plus 115 `_goose/unstable/*` methods: sessions, providers, extensions, recipes, schedules, skills, apps, local models, dictation, voice | Most features need UI work, not new backend APIs |
| Typed client | Generated TypeScript in `ui/goose-acp-client`; the same message types in Rust in `goose-acp-types` | The Rust types can be shared by both mobile apps |
| Remote access | `crates/goose-roaming`: peer-to-peer ACP over iroh, with key allowlists and live revocation. Opt-in build, not in releases | Reuse its stream interface and trust-book pattern |
| Earlier mobile tunnel | Removed from Desktop; docs say it is no longer available | No current pairing flow to extend |
| Authentication | One shared secret, also accepted as a `?token=` URL parameter | Must never be exposed to the internet or given to a phone |
| Authorization | All or nothing: any accepted client gets everything | Needs a policy layer |
| Default mode | `GooseMode::Auto`: tool calls run without asking | Unsafe default for remote prompts |

## 3. Changes goose needs first

### 3.1 One shared backend
Desktop used to start a separate `goose serve` for each chat window. Active runs and pending approvals live in that process's memory, so a phone attached to one window's server could not see or approve work in another.

**Status, 2026-12-30: done.** One goose serves every window and every paired phone. It stays up while a window is open or remote access is on, and stops when Desktop quits or crashes. Project hooks and recipes now follow each chat's or window's folder, because the server no longer runs in it. A window connected to an external goose doesn't share, so remote access can't be turned on there.

Consequences:
- Closing a window no longer stops its task while another window, or remote access, keeps goose running.
- If goose itself crashes, every window loses it, not just one.
- Scheduled jobs that relied on the server's folder now start in the home folder.

### 3.2 Runs that outlive a connection
By default goose cancels a run when the connection that prompted it drops.

**Change:** the server owns the run. For opted-in clients, disconnecting only detaches. Stopping requires an explicit cancel, a revocation or a host-side limit.

**Status, 2026-12-28: working in goose, off by default.** `goose serve --keep-runs` keeps a run going when its connection is lost. `session/load` then sends the saved history, anything not yet saved, and live output, with nothing missing or repeated. A pending approval waits instead of counting as a refusal. Closing the session or cancelling still stops the run, and so does losing a goose roaming connection, because revoking a roaming peer has to stop its work.

Still to do:
- A limit on how long a run, or an approval, may go unattended.
- Runs don't survive goose itself restarting.

**Gosling uses this.** Desktop runs one `goose remote` process that connects all phones to Desktop's own goose. It ends when Desktop or goose does. A phone's new connection replaces its old one, once goose has let go of the chat. Both apps reopen the last chat on return. Revoking a phone ends its connection and stops the tasks in chats where it sent a message or answered an approval, but not in chats it only read. If goose doesn't confirm that within about 10 seconds, remote access turns off and Desktop says to quit goose.

The bridge also lets through only the six ACP methods the apps use, and drops any MCP servers a phone supplies, because goose would start those as commands without asking. For the same reason it drops the extra settings a phone can attach to a new chat, such as a recipe.

**Phones and Desktop share one list of chats.** A paired phone can read and continue every chat Desktop lists. A chat it starts uses the folder chosen on the Remote access page; any other chat keeps its own folder. Sub-agent and other internal sessions stay hidden from phones.

### 3.3 Several clients on one session
Streamed output and approval requests went only to the connection that sent the prompt.

**Status, 2026-12-30: works with `--keep-runs`.** Every client that has a chat open gets its prompts, output and approvals live. The first answer to an approval wins and disappears from the others. Any client can stop a run. Clients also hear when the list, a title or a chat's history changes. If a client falls behind or the history was edited, goose tells it to load the chat again; this replaces the numbered event log planned earlier.

Still to do:
- A limit on how long an approval may wait unattended. Expiry must mean **deny**.
- Questions asked by extensions. Desktop shows them; the phone apps don't yet.

## 4. Architecture

```
 PHONE                         CLOUDFLARE                      LAPTOP / PC
+---------------------+     +---------------------+     +--------------------------+
| SwiftUI / Compose   |     | Worker              |     | goose-remote (new crate) |
| native UI           |     |  auth, rate limits  |     |  inner TLS endpoint      |
|---------------------|     |---------------------|     |  device trust book       |
| Rust core (UniFFI)  | WSS | Durable Object      | WSS |  policy gate + step-up   |
|  ACP, inner TLS 1.3 |<===>|  one per laptop     |<===>|  audit log               |
|---------------------|     |  joins two sockets  |     |--------------------------|
| Secure Enclave /    |     |---------------------|     | goose serve              |
| Android Keystore    |     | Push sender         |     |  sessions, tools, models |
+---------------------+     +----------+----------+     +--------------------------+
          ^                            |
          +------ APNs / FCM ----------+   "goose needs attention" (no content)

 |<============= inner TLS 1.3, mutual auth, Cloudflare cannot read =============>|
```

### 4.1 Relay (Cloudflare)
- The laptop holds one idle control socket. When a phone arrives, the Durable Object notifies the laptop, which opens a matching data socket. The object copies opaque bytes between the pair.
- Both sockets are inbound to the object, so WebSocket Hibernation applies. Outbound sockets do not hibernate.
- It stores only the laptop's relay public key and account ID, opaque device IDs with their relay public keys, push tokens and short-lived pairing tickets. **No message content is stored or queued.** If the laptop is offline, the phone is told so.
- Platform limits checked: 32 MiB per received message and a soft 1,000 requests/s per object. We send chunks of at most 64 KiB and coalesce streamed tokens.
- Cost: the free plan includes 100,000 Durable Object requests/day, with incoming WebSocket messages billed 20:1, and idle hibernating sockets have no duration charge. That suits development; budget for the paid plan in production. Measure cost per active user in phase 0.

### 4.2 Laptop
A new crate, `crates/goose-remote`, runs inside `goose serve` behind a `--remote` flag. It connects to the server in-process through the same kind of stream interface as `AcpStreamServer`, so the localhost port and shared secret are never exposed. Desktop gets a **Remote access** page with pairing, devices, permissions, activity and an off switch. It is **off by default**.

**Status, 2026-12-30: a first version works.** It has pairing, the device list, removal and an off switch, also in the tray. Approval is a native dialog opened by Desktop's main process, so page content can't approve a phone. The crate runs in its own `goose remote` process rather than inside `goose serve --remote`. It reaches Desktop's goose over a random localhost port, with a random secret and a pinned certificate. Not built: the OS login prompt, roles, activity, and a packaged Windows, Linux or macOS build that includes it.

### 4.3 Mobile
Two native apps over one shared Rust core.

| Layer | iPhone | Android |
|---|---|---|
| Screens, camera, biometrics, notifications, hardware keys | Swift, SwiftUI | Kotlin, Jetpack Compose |
| Pairing, encryption, reconnection, ACP | `goose-remote` and `goose-mobile` (Rust, bound with UniFFI) | The same Rust code |

- **Why native:** direct use of hardware keys, biometrics, push and lock screen progress, with no JavaScript runtime or npm dependency tree in an app that can control a computer.
- **Why shared Rust:** pairing and encryption get one implementation, one test suite and one review, and match the laptop exactly. The private key stays in phone hardware; Rust only asks for signatures.
- **Cost:** every screen is built, tested and maintained twice. Build each feature on iPhone first, then Android, against one shared set of test scenarios. Move chat state into the core only if two copies become a problem.

### 4.4 Alternatives considered

| Option | Verdict |
|---|---|
| **Blind relay + inner TLS** | **Recommended.** Uses your Cloudflare account, works over plain HTTPS, supports push and gives Cloudflare no plaintext |
| Existing iroh roaming | Strong fallback. Official Swift and Kotlin bindings exist and traffic can go direct. But it doesn't use Workers, still needs a push service, and its default relays sit under a maintainer-named domain. Keep the transport swappable so it can be added later |
| Cloudflare Tunnel to `goose serve` | Rejected. TLS terminates at Cloudflare, so it could read prompts, code and the shared secret, and that secret grants everything |
| Worker that understands ACP | Rejected. One Worker compromise would control every laptop |

## 5. Security design

### 5.1 What each attacker gets

| Attacker | Result |
|---|---|
| Relay or Cloudflare account compromised | Metadata (IP addresses, timing, volume), push tokens, denial of service. Cannot read, alter or inject commands |
| Pairing QR photographed | Needs the unused ticket within 2 minutes **and** your approval on the laptop with matching codes |
| Account taken over, or rogue support staff | Can disconnect laptops and see account metadata. **Cannot pair a phone, read content or run commands** |
| Someone secretly enables this on another person's computer | See 7.3: visible indicators and a reporting route. Cannot be fully prevented |
| Phone stolen, locked | Nothing usable without unlocking; revoke it from the laptop |
| Phone stolen, unlocked | App lock blocks entry; step-up actions need biometrics |
| Phone OS fully compromised | Can act as the phone while connected, and could mislead you into approving. Limited by role, step-up and revocation, not eliminated |
| Malicious web page or file read by the agent | Can try to trigger tool calls. Limited by approval mode and full command display |
| Laptop user account compromised | Out of scope: the attacker already has goose |

### 5.2 Keys and encryption
- **Inner channel:** TLS 1.3 via `rustls`, already in the workspace and configured to prefer post-quantum key exchange. This avoids designing a protocol. Both sides pin each other's public key; public certificate authorities are not trusted. Resumption and 0-RTT are off, so every connection proves key possession.
- **Phone identity key:** P-256, non-exportable, in the Secure Enclave or Android StrongBox/TEE. Phones offering only software keys are refused.
- **Phone approval key:** a second hardware key that requires biometrics for every signature and is invalidated if enrolled biometrics change.
- **Laptop identity key:** in the OS keychain, with a `0600` file fallback for headless machines.
- **Relay keys:** separate, and useful only for getting past the relay's front door.

### 5.3 Pairing
1. On the laptop, choose **Pair phone** and confirm with the OS login prompt where available.
2. A QR code shows the relay address, laptop ID, laptop key fingerprint and a random single-use ticket that expires in 2 minutes.
3. The phone derives two values from the ticket: one admits it to the relay, the other is sent only inside the inner TLS channel. The relay therefore cannot complete pairing itself.
4. Both screens show a six-digit code derived from the TLS session. You compare them, pick a role and approve **on the laptop**.
5. The laptop stores the phone's public keys. No reusable password or token is created.

New devices can only be approved on the laptop, never from another phone.

### 5.4 Authorization
The laptop checks every ACP request before goose sees it. Unknown methods are **denied**, so new goose features aren't exposed by accident.

| Role | Allows |
|---|---|
| Viewer | Read sessions and status. Transcripts can still contain sensitive data |
| Operator | Viewer, plus prompt, steer, cancel and approve once. **Can cause code execution** |
| Full control | Everything in section 6, with step-up where required |

**Step-up:** the laptop issues a one-time challenge covering the exact method, parameters, device and connection. The phone signs it with the biometric key. It is required for:
- adding or changing extensions, since a stdio extension is an arbitrary command
- saving provider credentials or writing any config key not on a safe list
- switching to Auto mode, "always allow", or changing tool permissions
- prompting a session already in Auto mode (one approval lasts 15 minutes for that session)
- creating or editing schedules, importing recipes, skills or apps, and bulk deletes or exports

**Safer remote defaults:** sessions started from the phone use `smart_approve`, not Auto. Working folders are limited to roots chosen on the laptop. That limits what the phone can select; it is **not a sandbox**, because the agent's shell can still reach other files.

**Secrets are write-only from the phone.** goose currently masks secrets but reveals leading characters, and ordinary config can contain sensitive values. Remote replies return only "set / not set", and `config/read-all` is filtered.

### 5.5 Approvals
Show the full command, folder, tool and session, never silently shortened. No approving from a lock-screen notification: the tap opens the app, which unlocks first. "Allow once" is the default.

### 5.6 Revocation and audit
- Revoking closes connections immediately, removes the device from the relay, **cancels runs it started** and kills their child processes. That last part is new work: goose notes that spawned processes can outlive a dropped connection today.
- Unused devices expire after 90 days. A tray switch disconnects everything.
- The laptop logs connections, methods, approvals and denials per device, without prompt text or secrets. It aids investigation but is not tamper-proof against someone with shell access.

### 5.7 Relay hardening
Signed challenges for every socket, no credentials in URLs, per-IP and per-device limits, caps on size and connections, strict expiry, no payload logging. Cloudflare's built-in rate limiter is approximate, so strict limits live in the Durable Object. Registering a laptop requires a signed-in account (7.1). Deploys use a scoped token from protected CI.

### 5.8 Push and data on the phone
Push contains only a generic message and an opaque ID. Apple, Google and the relay still learn that an event happened. Transcripts are memory-only by default; an optional cache is encrypted and excluded from backups. Hide app-switcher previews and keep content out of crash reports.

## 6. Feature coverage

| Feature | Backend today | Mobile approach |
|---|---|---|
| Chat, steer, cancel, images, session management | Yes | Direct, after section 3 |
| Tool approvals and questions | Yes | Direct, after 3.3 |
| Models, providers, modes, extensions, permissions | Yes | Direct, with step-up |
| Recipes, schedules, skills, prompts, slash commands | Yes | Direct |
| Local model download and settings | Yes | Phone controls it; models stay on the laptop |
| Dictation | Yes | Record on phone, transcribe through the laptop |
| Live voice | Yes, WebRTC | Phone connects media to the voice provider; signalling uses our channel. **This audio bypasses our inner TLS** |
| MCP Apps | Partly; UI proxy is loopback-only | Isolated web view with no access to keys or the native app. Needs its own review |
| Provider sign-in | Partly | Device code works remotely; browser callbacks may need the laptop |
| Folder and file pickers, git worktrees, `.goosehints`, recent folders | Electron-only | New typed host methods limited to allowed roots |
| Desktop settings, keep-awake, restart backend | Electron-only | Small allowlisted bridge to Electron |
| Dock icon, window layout, keyboard shortcuts | Electron-only | Not applicable on a phone |

"Complete control" here means every goose capability, not a remote desktop. Add a CI check that fails when an ACP method has no mobile policy entry and coverage status.

**Hard limit:** a sleeping, offline or powered-off laptop cannot be reached or woken by this design. goose has a keep-awake setting, which matters more once remote access is on.

## 7. Running it as a public service

### 7.1 Accounts
**The account belongs to the laptop. The phone never signs in.** You create it in a browser from Desktop's Remote access page, then pair phones by QR code. This keeps credentials off the phone and fits Apple's rule that apps without significant account features work without a login.

- **Sign-in:** passkeys, with verified email for recovery. No passwords.
- **An account can:** register laptops, list them, disconnect or remove them, see usage, export data and delete itself.
- **An account cannot:** approve a phone, change a phone's role or read content. Laptops ignore any such instruction from the service. Recovery by email therefore can't become laptop access.
- **Lost phone:** revoke it on the laptop. If you can't reach the laptop, sign in from any browser and disconnect it from the relay.
- **Sensitive account actions** need a fresh passkey check and send an email notice.
- **Data held:** email, passkey public keys, laptop and device IDs, usage totals. Laptop names stay on the laptop and phones.
- **Deletion:** removes registrations and push tokens and closes connections. Offer it on the web and link to it from the app, even though the app doesn't create accounts.
- **Self-hosting:** publish the relay so people can run their own without an account. Push for official app builds still needs our push credentials, so self-hosted relays start without push.

### 7.2 Limits
Starting values to tune during beta, enforced in Durable Objects:

| Item | Starting limit |
|---|---|
| Laptops per account | 3 |
| Phones per laptop | 5 |
| Phones connected at once, per laptop | 2 |
| Pairing attempts | 10 per hour per laptop |
| Relay traffic | 5 GB per account per month |
| Push | 60 per hour per phone, with similar events combined |

**In the test relay now** (no accounts yet, so these are per address or per laptop):

| Limit | Value |
|---|---|
| New connections, per address | 120 at once, then 2 a second. One IPv6 /64 counts as one address |
| Connections not yet signed in, per laptop | 16. The oldest is dropped, so strangers can't lock the owner out |
| Signed-in connections, per laptop | 24 |
| Messages, per laptop | 20,000 at once, then 50 a second |
| Traffic, per laptop | 64 MiB at once, then 128 KiB a second |
| Laptop's messages to the relay itself | 60 at once, then 1 a second |
| Data kept for an absent laptop | 1 hour |

Durable Objects do the counting, one per address and one per laptop. Cloudflare's built-in rate limiter is only a rough outer filter: set to 240 a minute, it let through 700 connections in 29 seconds (measured 2026-12-29). Even refused requests use the Worker's own request allowance, so **production needs a custom domain** with firewall rules that act before the Worker; `workers.dev` can't have them.

At a limit, slow down or refuse new connections with a clear message. Do not cut off a stop command: reserve capacity for cancel and revoke.

### 7.3 Abuse handling
We cannot inspect encrypted content, so controls rely on identity, volume and what users can see on their own computer.

| Abuse | Response |
|---|---|
| **Covert control of someone else's computer** (malware or an abusive partner) | The most serious misuse. OS login to enable; permanent tray or menu bar indicator; notice on every new phone and connection; periodic reminder that remote access is on; no silent setup in consumer builds |
| Scams that talk someone into pairing | Pairing screen states plainly that the phone will be able to run commands and read files, and warns against approving for someone who contacted you |
| Relay used as a general tunnel | Traffic and connection limits; terms of service |
| Fake accounts | Email verification, Turnstile on the web sign-up page, rate limits |
| Connection floods | Reject before waking a Durable Object where possible; Cloudflare protection; per-account limits |
| Modified clients | Assume they exist. The code is open, so app attestation is only one signal, never a security boundary |

goose is open source, so someone could remove the indicators from their own build. We can refuse them the hosted relay when reported, not stop them entirely.

**Process:** a public report form that needs no account; written severity levels; the power to suspend an account or laptop at the relay; logged decisions, an appeal route, and two-person approval for bulk action. Suspension stops relaying only. It never touches the laptop, and local goose keeps working.

### 7.4 Relay operations
- **Environments:** separate Cloudflare accounts for development, staging and production. Hardware-key sign-in, least privilege, and a second reviewer for production changes.
- **Targets (proposed):** 99.9% monthly availability; connection set-up under 2 seconds at the 95th percentile.
- **Monitoring:** synthetic laptop-to-phone checks from several regions, plus connection failures, latency, push failures, suspensions and spend. Metadata only, never payloads.
- **Releases:** staging, then a gradual rollout with rollback. Each Durable Object runs only one version at a time, so test mixed Worker and object versions. Clients reconnect with random delays to avoid a stampede.
- **Compatibility:** support the current and previous protocol versions. A signed minimum-version notice can block versions with known vulnerabilities.
- **Emergency switches:** pause pairing, pause push, block a version, suspend a laptop, or stop the relay.
- **Data location:** an object's jurisdiction (EU or US) must be chosen when it is created, and objects don't currently move afterwards. Ask at laptop registration; changing it means registering again.
- **Retention (proposed):** connection metadata for 30 days, security and abuse records for 12 months, deleted accounts purged within 30 days. Confirm with counsel.
- **Outages:** goose keeps working locally and running tasks continue. Pending approvals wait, then expire as denied.
- **Incidents:** runbooks for relay compromise, leaked push or signing keys, a malicious release and account database exposure. Practise each before launch.

**A malicious app or desktop update could bypass everything here.** Protect release signing with hardware-backed keys, two-person approval and build provenance.

### 7.5 Support
- **Self-service first:** a connection checker that says which leg failed (phone, relay, laptop asleep, version), plus setup guides and a status page.
- **Diagnostics:** created on the device, redacted, shown to the user before sending and deleted after 30 days. goose's existing diagnostics may include session content, so remote support needs its own narrower bundle.
- **Staff access:** account status and connection metadata only. Support can never pair, approve, impersonate or read content, and every lookup is logged.
- **Channels:** normal support, a separate abuse form, and a private security address with a disclosure policy. Lost phones, account takeover and covert-control reports go first.
- **Staffing:** a relay people depend on needs an on-call rota of at least two people. Without that, launch as a beta with no uptime promise.

### 7.6 Store, legal and brand

| Topic | What it means here |
|---|---|
| **Apple 4.2.7, remote desktop clients** | Covers apps that mirror software running on another computer, and requires a local network. Gosling mirrors nothing: it exchanges messages with goose, as Claude's mobile app does with Claude Code sessions on a computer. We read the rule as not applying. Low risk, but a reviewer could misread the app, so explain this in the review notes and test it with an early external TestFlight beta |
| Apple 2.1, review access | Reviewers need a working laptop to connect to. Provide an isolated demo host with fake data |
| Apple 2.5.2 and 4.7, downloaded code and mini apps | Agent code runs on the laptop. MCP Apps shown in the phone app raise extra duties, so leave them out of the first release |
| Apple 5.1.2, third-party AI | Before the first prompt, name the AI provider that receives data and get permission. Ask again when the provider changes |
| Google Play, new personal accounts | Closed test with at least 12 testers for 14 continuous days before production. Accounts and AI-content declarations also apply |
| Payments | Launch free. A paid tier sold elsewhere and used in the iOS app may also need in-app purchase. Decide before promising paid features |
| **Name: Gosling** | The app has its own name and logo, so it does not present itself as an official goose app. Two checks remain. The goose project used "gosling" as the code name for its 2025 Android agent, so ask its stewards whether they object. Then run a trademark search in launch countries. Describe it as "works with goose" only in wording they accept; the Apache licence does not cover trademarks |
| Privacy and terms | Privacy policy, terms, sub-processor list, data-request process and store privacy labels. Needs a lawyer, including on EU and UK rules |

goose already includes PostHog telemetry. Review it so remote-access events never carry content, commands or paths.

## 8. Delivery plan

Each phase ends at a gate; do not start the next until it passes.

**Phase 0: prove the risky parts**
- Inner TLS through a Durable Object, using hardware keys, on a real iPhone and Android phone over cellular.
- The Rust core running inside native iPhone and Android apps, including streaming.
- Ask the goose stewards about the Gosling name and whether they want this upstream. Run a trademark search before paying for final logo work.
- *Gate:* both prototypes work, reconnection is reliable, and cost and latency are measured. If inner TLS with hardware keys fails, revisit iroh.

*Status, 2026-12-28: the relay works on Cloudflare, tested with the laptop and a command-line phone on one Mac. Gate not yet passed.*

| Question | Result |
|---|---|
| Does TLS 1.3 work through a Durable Object? | Yes, on Cloudflare itself, with post-quantum key exchange only |
| Can it carry goose? | Yes. Installed goose 1.64.0 was paired, listed and prompted through the live relay, using a fake model |
| Can the identity key live in hardware? | Yes on this Mac's Secure Enclave (under 10 ms per connection). iPhone and Android not tested |
| Do the protections hold? | All automated tests pass. Removing each of 12 protections in turn made a test fail |
| Does the Rust core run in a native iPhone app? | Yes, in the Simulator: pairing, streamed replies, approvals, stop and reconnect all worked with goose 1.64.0. It compiles for a real iPhone at about 8 MB, but hasn't run on one |
| Does the same core run in a native Android app? | Yes, in an Android 16 emulator, with the same results as iPhone. It hasn't run on a real phone |
| Does it survive idling and dropouts? | Yes. A connection worked after 35 idle seconds, and a phone got back in about 1 second after the laptop returned |
| Speed over the internet | Connect 0.7-0.9 s; round trip 75-150 ms, crossing the internet four times; 8 MiB each way in about 7 s |

The two ends shared one home connection, so cellular results will differ.

Still open: real phones, cellular, cost, and the questions for the goose stewards.

Learned while building:
- Flow control needs its own path, because two busy endpoints otherwise deadlock.
- An endpoint must wait for the close to be acknowledged, or the last data is lost. This appeared only on a real network.
- Each connection makes the laptop open a second socket on demand. Keeping a spare one open would probably cut connection time; measure this in phase 2.
- A new `workers.dev` address returned some 404s for the first minutes. Clients should treat an unexpected 404 as temporary.
- The official ACP Rust library doesn't build for iOS, because it also starts agent processes. `goose-mobile` uses only its message types.
- The laptop, not the phone, sets the folder goose works in.
- goose asks for approval only in a mode that requires it. The remote default must not be `Auto`.
- Android scanning goes through Google Play services, which sees the single-use pairing code. Before launch, decide whether to accept that or scan inside the app, which also covers phones without Google services.
- Android 14 can't create a key that needs an unlocked phone until a screen lock is set. The app says so. Android 16 can.
- The pairing QR code is dense. Encoding the keys as bytes rather than hex text would shrink it.

**Phase 1: goose foundation**
- Shared backend, detached runs, event replay, multi-client approvals.
- *Gate:* two desktop clients can watch one run, either can approve, and killing one doesn't stop it. Existing tests pass.

*Status, 2026-12-30: gate passed on macOS with a stand-in model, using two Desktop windows and the iPhone and Android apps in simulators. Limits on unattended runs are still to do.*

**Phase 2: secure bridge, no app yet**
- `goose-remote`, the Worker, pairing, policy gate, step-up, revocation, audit and the Desktop page. Drive it with a command-line test client.
- Accounts, laptop registration, limits and suspension, because they shape the relay's data model.
- *Gate:* security tests below pass and the design has an independent review.

**Phase 3: mobile MVP, private alpha**
- Pairing, session list, chat, live tool activity, approvals, steer, cancel and push, on both platforms.
- *Gate:* start a task, lose signal, get a push, reconnect with nothing missing, approve and finish.

**Phase 4: closed beta**
- Monitoring, emergency switches, abuse form, connection checker, support tools, policies and store listings. TestFlight and Google's closed test.
- Add models and modes, extensions and providers, recipes and schedules.
- *Gate:* external penetration test with serious findings fixed; incident drills done; limits tuned from real use; on-call staffed.

**Phase 5: public launch**
- Invite waves, then open sign-up, with a staged rollout. Relay source and security design published; bug bounty considered.
- *Gate to open sign-up:* availability target met for 30 days and support keeping up.

**Phase 6: full control**
- Skills and local models, files and settings, voice, then MCP Apps after separate security and store review.
- *Gate:* every method has a coverage status and policy entry.

### Security tests that must pass
- A hostile relay that reads, alters, replays, reorders, drops and cross-connects traffic never gets plaintext or an accepted command.
- Reused, expired and raced pairing tickets fail.
- Every ACP method is tested against every role; unlisted methods are denied.
- Step-up signatures fail if replayed, altered or used by another device.
- Revocation mid-run stops the run and its child processes.
- Two clients answering one approval yields exactly one decision.
- A fully compromised account, and every support tool, fails to pair a phone or run a command.
- Suspension and limits never block cancel or revoke.
- Fuzzing covers relay frames, pairing data and the policy parser.

## 9. Main risks

| Risk | Response |
|---|---|
| An Apple reviewer mistakes the app for a remote desktop | Clear review notes and an early TestFlight beta; appeal if needed |
| Covert use against another person | Section 7.3. Residual risk remains |
| Running a service outlasts building it | Beta without promises until on-call and support are staffed |
| `_goose/unstable/*` methods change | Negotiate versions at connect; support a defined range; deny unknowns |
| Shared backend means one crash affects all windows | Automatic restart and session recovery; ship behind a setting first |
| Fork drifts from upstream goose | Keep new code in separate crates and folders. For upstream PRs, `AGENTS.md` requires a **Ready** issue first |
| Hardware key behaviour differs across Android phones | Test a device matrix; state supported versions |

## 10. Decisions

**Made:** public release, using a hosted Cloudflare relay. The mobile app is called **Gosling**, with its own logo to be designed later. The apps are native (Swift and Kotlin) over a shared Rust core.

**Still needed**
1. **Upstream or separate product?** Upstream reaches more users but needs maintainer agreement. Separate gives control but needs a maintained goose build. Gosling's own name works either way.
2. **Who operates it?** A company or individual must hold the store accounts, contracts and legal responsibility.
3. **Default role:** the plan assumes Full control with step-up. For the public, Operator by default with an upgrade on the laptop is safer, and is my recommendation.
4. **Free or paid?** The plan assumes free with limits at launch.
5. **Code location:** assumed `crates/goose-remote`, `crates/goose-mobile`, `ui/mobile/{ios,android}`, `services/remote-relay`.

## Sources

Code: `crates/goose/src/acp/`, `crates/goose/src/agents/session_runtime.rs`, `crates/goose-roaming/{README,SECURITY}.md`, `crates/goose-cli/src/cli.rs`, `ui/desktop/src/main.ts`.

Rules: [App Review Guidelines](https://developer.apple.com/app-store/review/guidelines/), [Play account deletion](https://support.google.com/googleplay/android-developer/answer/13327111), [Play AI content](https://support.google.com/googleplay/android-developer/answer/14094294), [Play testing requirement](https://support.google.com/googleplay/android-developer/answer/14151465), `CUSTOM_DISTROS.md`, `LICENSE`.

Platform: [Durable Object WebSockets](https://developers.cloudflare.com/durable-objects/best-practices/websockets/), [limits](https://developers.cloudflare.com/durable-objects/platform/limits/), [data location](https://developers.cloudflare.com/durable-objects/reference/data-location/), [gradual deployments](https://developers.cloudflare.com/workers/configuration/versions-and-deployments/gradual-deployments/), [pricing](https://developers.cloudflare.com/durable-objects/platform/pricing/), [rate limiting](https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/), [iroh language support](https://docs.iroh.computer/deployment/other-languages).
