# Rhema Code

```
curl -fsSL https://get.rhema.rs/code | sh
rhema
```

Rhema Code is a terminal-based coding agent, built on the Rhema agent framework.

<img align="center" src="../../.github/img/rhema-code.png">
<div align="center"><em>The Rhema Code TUI.</em></div>

## Features

### Onboarding

The first start (no config yet, or a wizard left unfinished) runs a setup wizard: a welcome step introduces it, and the rhema logo sits on a progress rail beside the steps, with a check on the ones passed, a filled dot on the current one, and a hollow dot on the ones ahead. After the welcome the wizard asks for the default profile, listing the config's profiles (`personal` and `work` on a fresh setup) with an add row for a new name; the pick becomes the profile the rest of the wizard writes to. Then come a provider login, a model pick from that login's catalog, the color palette (previewed live as the rows move), an icons step that draws both glyph sets in place (pick Nerd Font if your terminal font carries them, Unicode if they read as boxes), and the bundled skills' on/off switches. `rhema onboard` runs it again any time. Nothing else gates the session: a config without a model or a login still opens the chat, the footer names what is missing in red, and `/model` or `/login` is one keystroke away.

On terminals that speak the kitty graphics protocol (kitty, Ghostty) the wizard draws the logo as an image; everywhere else it falls back to the wordmark. Set `RHEMA_NO_IMAGES` to keep it text.

### Text selection

Drag with the left button over the transcript to select the text between the cell the drag started on and the cell it reached. The selected cells render reversed, and releasing the button copies the text to the system clipboard. The copy also always goes to the terminal with OSC 52, the sequence that carries it over ssh, through tmux, and out of a container, where the desktop clipboard the process reaches is not the one the user pastes from; terminals without the sequence ignore it. Where the terminal drops the sequence itself (the VTE family: gnome-terminal, ptyxis, GNOME Console, and Konsole), a copy cannot cross, and the release says so: hold shift while dragging to make the terminal's own selection, then the terminal's copy key, ctrl-shift-c, takes the text. Any key, the wheel, or a fresh click clears the highlight, and a selection only covers the rows currently on screen.

### Links

A link in an assistant reply renders as its label, and the label is clickable: a left click opens its target in the default browser, and a missing launcher gets a notice instead. Only `http` and `https` targets open; any other scheme stays plain text, so model output cannot hand the desktop a local file or an unknown URI handler. Dragging across the label still selects it, so a link reads and copies like the rest of the transcript.

### Transcript scroll

The wheel and PgUp/PgDn walk the transcript's history; scrolling back down to the tail returns to the live conversation. While the conversation runs past the viewport and you are scrolled up into the history, a rail appears in the right margin: the brighter thumb marks the part of the content on screen, and dragging the rail (or clicking anywhere on it) moves the window there. At the tail the rail is off, so the reading column stays clean by default. The rail lives in the margin the wrap already leaves free, so it never re-wraps a block, a transcript that fits its viewport draws none, and `scrollbar: false` keeps the margin bare at any scroll position.

### Bash summaries

A `bash` tool call in the transcript shows the effects the command names instead of the raw shell line: one work-log row per action kind, with its icon, a label, and a muted target detail. The action label carries the secondary ink and the file paths or trailing detail sit darker in the hint ink, whether one file or a group. One file reads as `▤ Read src/lib.rs`; several read as `▤ Read 12 files · src/lib.rs, …`. The count and the first four paths show; longer lists end in an ellipsis. Rows keep one tab of air on each side, so they ellipsize to the inset column instead of running edge to edge. Directory changes are omitted from the summary, so a command that only changes directory keeps the raw command row. Git actions from the filter's git rules get their own rows, such as `⑂ Checked git status` and `⑂ Staged 2 files · a.rs, b.rs`. Rhema's shell macros are registered with the filter as custom programs: `search` shows `⌕ Searched the web for rust async book`, `see` shows `◉ Viewed screenshot.png`, `job` shows `▶ Started job npm run dev`, and `decide` asks a decision model with `⁂ Asked a decision model`. A nonzero exit code stays flush right inside the right inset on the last row; success shows no code. Commands the intent filter does not recognize, commands that mix in an unknown program, and commands with no modeled effects fall back to a command row with the run icon: `❯ Ran cargo test`. The Nerd Font set uses Material Design glyphs for the tool and command icons.

### Editing

The box speaks readline. ctrl-a and ctrl-e jump to the ends of the line under the cursor, ctrl-b and ctrl-f (and the plain arrows) move one character, ctrl-left and ctrl-right move one word, which alt-left and alt-right also do where the terminal sends those, and alt-b and alt-f do anywhere: readline's own spellings, two plain bytes the desktop leaves alone. That matters on macOS, where Mission Control claims Control+Left/Right for its spaces before any terminal sees the pair. ctrl-w and alt-backspace take the word before the cursor, alt-delete the word after it, ctrl-u the text between the cursor and its line's start, ctrl-k the rest of its line, and ctrl-y puts the last kill back at the cursor. ctrl-p and ctrl-n walk the prompts already sent, and stepping past the newest one hands back the line ctrl-p replaced; a line carrying a chip is not kept, an attachment has no payload to recall with, so the keys are inert while the box holds one. ctrl-c copies the transcript selection like the terminal's copy key, and with nothing selected it cancels the line. ctrl-d deletes the character under the cursor, and quits only once the line is empty. ctrl-j and alt-enter add a line. ctrl-v pastes, in its own section below. A key that seems to do nothing can be traced: `RHEMA_KEY_TRACE=1 rhema 2>keys.log` names every press the app decoded, and `cat -v` in the same terminal shows the bytes the terminal actually sends. A press missing from the log never reached the app, or came in an encoding the parser drops; one logged as another key was decoded differently than the keyboard intended.

### Pasting

Ctrl-v pastes the system clipboard: an image lands as a chip (RGBA re-encoded as PNG, up to 5 MB per image, the same limit the `see` staging refuses at), text joins the input inline or as a chip past three lines. A larger image is refused at the key with a notice naming the count and the limit. Where the terminal binds its own paste, ctrl-shift-v usually, text arrives as a bracketed paste; an image does not, terminal paste is text-only. With no desktop clipboard to connect, an ssh hop or a plain TTY, ctrl-v says so in a notice instead of staying silent, and an image rides a file: save it in the checkout and name it in the prompt, the `see` command shows it to the model.

### Prompts

What you send sits on the right in a rounded bubble, capped at three quarters of the transcript's width. A multi-line prompt keeps its breaks, and a paste or an image stays a chip inside the bubble. The bubble is a hairline frame on the page's own ground, nothing bleeds around it, and `background: native` keeps your theme's background inside it, so every terminal draws the same bubble. Where the terminal speaks the kitty graphics protocol *and* honors the text layer above a below-text image (kitty and Ghostty; WezTerm composites images over the glyphs, so there the bubble stays ink-only), the frame is backed by a card: a translucent accent tint with the same rounded corners, composited under the glyphs and the text through `z=-1` placements. The tint fills only the inner half of each frame cell, so the card is tangent to the hairline on all four sides and never overhangs it. The tint rides at the card's opacity over any ground, so it works in both background modes. `RHEMA_NO_IMAGES` forces the ink-only frame.

### Rich settings

The Providers page of `/settings` shows account usage under every saved
login in the active profile. Opening the page fetches each login
independently, and a turn that finishes while the page is open refreshes
them. GLM Coding Plan shows its 5-hour and weekly limits, OpenCode Go its
5-hour, weekly, and monthly limits, Mistral its remaining budget,
OpenRouter, DeepSeek, and Vercel AI Gateway their remaining credit,
GitHub Copilot its remaining premium requests, and Vercel Token Pass its
remaining pass credit. A provider without a usage endpoint says
`not reported`; a failed fetch says so beside that login instead of
showing an old figure. Each line is labeled `Usage left`. Percentages
below 5% and dollar balances below $2 use the theme's error color. The
footer and Usage page still show only the active provider's allowance.

<!-- TODO Screenshot -->

### Colors

The look and feel is machine-owned: it lives in `config.yaml`, not in flags. The `colors` key picks the palette, the setting defaults to `rhema` and cycles live from the Appearance page of `/settings`:

```yaml
colors: rhema          # rhema | aquamarine | black-and-white | dracula | catppuccin-* | nord | gruvbox | solarized | m3-you | custom
theme: dark            # dark | light, the palette's appearance
background: rhema      # rhema | native, the palette's fills, or the terminal's own background
icons: unicode         # unicode | nerd, the UI's icon flavor
cursor: default        # default | block | line | underline, the input caret's shape
scrollbar: true        # true | false, the transcript's scrollbar
m3_source: "#6750A4"   # the m3-you seed color (#RRGGBB), optional
custom:                # the custom palette's tokens (#RRGGBB), optional
  dark:
    ground: "#1E1E2E"
    accent: "#89B4FA"
    # ... every token name; anything left out reads as the rhema default
  light:
    ground: "#EFF1F5"
```

`background: native` hands the page's fills back to the terminal: panes, dialogs, and the transcript well paint nothing, so your theme's own background shows through and rhema colors only the ink (text, borders, accents, code-block markers) and the prompt bubbles' frames, the protocol card still backs the bubbles there, its translucent tint compositing over whatever ground the terminal keeps, but the page's own panels stay ink-only. The default `background: native` hands the page's fills back to the terminal; `background: rhema` paints the palette's fills, the design the palettes were drawn for. The toggle is live from the Appearance page of `/settings` (the `b` key), like the theme and icons ones.

`cursor` picks the input caret's shape: `default` leaves the terminal's cursor alone, which keeps the shape your shell left in place (a line at a prompt under shell integration), `block` asks for a steady block, `line` for a steady bar (`|`), and `underline` for a steady underscore (`_`). The choice cycles live from the Appearance page (`enter` or the `s` key) and is written back to the config. A terminal without support for DECSCUSR ignores the request and keeps its own cursor.

`scrollbar` turns the transcript's scroll rail on or off. It defaults to `true`, so the rail draws while you read back through history. Set it to `false` for a clean right margin; the wheel and PgUp/PgDn still scroll. Toggle it live from the Appearance page (`enter` or the `r` key), and the choice is written back to the config.

Every palette ships both appearances. Rhema is the design the TUI was drawn against; Aquamarine and Black-and-white restyle the same slots; Dracula maps the official colors onto them (its light side is derived, since Dracula ships no official light variant). The Catppuccin flavors (`catppuccin-frappe`, `catppuccin-macchiato`, `catppuccin-mocha`) use the official hexes in the roles their [style guide](https://github.com/catppuccin/catppuccin/blob/main/docs/style-guide.md) defines; `theme: light` reads Latte, the set's only light flavor, since the guide forbids blending flavors inside one theme. Nord, Gruvbox, and Solarized map the canonical hexes the same way (Gruvbox and Solarized ship official light sides; Nord's light side is derived, as it ships dark only). M3 You generates a [Material 3](https://m3.material.io/styles/color/system/overview) tonal-spot scheme from a seed color: set `m3_source` to a color picked from your wallpaper (a terminal cannot see it), and the whole UI, grounds, text, accent, status colors, derives from it. Without a seed it uses Material's baseline purple.

`custom` reads every color from the config, which is the hook for external generators: a wallpaper watcher or scheme tool (pywal, [matugen](https://github.com/InioX/matugen), a shell one-liner) computes a scheme and writes the `custom` block, and rhema picks it up on the next start. Tokens are named after the design slots (`ground`, `surface`, `text`, `accent`, ..., all seventeen); anything left out, or written in a form that is not a `#RRGGBB` color, reads as the rhema default for that slot, so a file overriding two tokens is still a valid palette. An appearance the file does not give reads as the other one's full scheme, so a generator writing only `dark` still paints on light terminals.

### Customizable, scriptable system-prompt

```
rhema system edit
```

The above command lets you edit the system prompt in your `$EDITOR`. It uses a Jinja template (`minijinja`), so you can customize the skills part, the tool part, etc.

`rhema system show` prints the exact prompt the next turn in this workspace would send, sections included (the environment report, your `USER.md`), resolved against the stored profile's sandbox kind, rendered as styled markdown on a terminal, byte-exact when piped.

### Environment report & USER.md

Every session's system prompt carries an environment report: the OS, date, model, harness, shell, the workspace's git branch, and which of the coding tools are installed (defined in `crates/rhema-host-agent/environment.yaml`, the file holds every text the report renders, as templates). When ripgrep answers, the report says so. Search with `rg` (it respects `.gitignore`; `-uu` also searches ignored files). In a sandbox session (`docker`, `ssh`) the report claims no host facts; it names the sandbox kind and its workspace, and tells the agent to probe the machine itself. The report is stamped once **at conversation start** and carried in the session. Resumes, model-less rebuilds, and thinking changes reuse the same bytes, so the prompt prefix stays byte-identical and the provider's prompt cache holds; a sandbox or model switch re-reports, because the machine or the model is a fact that changed.

What the probe finds missing shows up for you, not in the prompt: the terminal UI shows a dim `missing tools: fd, jq, ask the agent to install them` strip above the footer until the conversation starts, and `rhema run` prints the same note on stderr. The install itself stays conversational, ask the agent, and it detects your package manager and installs through the approval gate, where a password-prompting `sudo` is a conversation rather than a keystroke. No install commands ride the prompt: which package holds a tool is the package manager's question, answered live when you ask, not a machine-dependent claim to memorize up front.

Your own preferences ride the same prompt: create `USER.md` in the config directory (`~/.config/rhema/USER.md`) and its contents render verbatim into every session's system prompt, tone, conventions, anything you want the agent to always know about you. A missing or blank file renders nothing.

### ACP (Agent Client Protocol) support

You can use Rhema Code directly in your editor or orchestrator, using the Agent Client Protocol.

```sh
rhema acp
```

An editor launches the above command and directly talks ACP with Rhema Code.

`rhema acp` serves protocol v2 by default; `--protocol v1` retains the older request/response turn contract. Model select values use `<instance>/<model>`, so profiles with several logins for one provider keep every catalog row distinct. Older `<provider-kind>/<model>` switches still resolve through the active instance when the kind matches.

The initialize metadata advertises Rhema extensions under `rs.rhema/capabilities`. Protocol v2 accepts plain-text prompts as steering while a turn runs and marks those updates with `rs.rhema/steering`; v1 keeps baseline ACP prompt queuing. Clients that do not read the extension metadata retain baseline ACP behavior.

### Profiles

Rhema Code ships with two default profiles `work` and `personal` that let you manage your different subscription contexts. Each profile can store any amount of subscription instances. The profile you choose in a folder is remembered there, and its subfolders inherit it until one of them chooses its own.

The add dialog opens on three groups: Subscriptions, API / Pay-as-you-go, and Local/Custom. Each group lists only its providers, so the subscriptions stay apart from metered keys and a local server. Local/Custom offers **llama.cpp**, **Strata**, **QEngine**, and a Custom OpenAI-compatible API row. The three named servers ask for the server URL (blank keeps their default) and an optional bearer key; the custom row asks for the endpoint's base URL and a key. Hosted providers use their own fixed routes and ask only for the key.

Login keys are stored in an encrypted file under the config directory (`secrets.age`), with its generated key under the state directory (`secrets.key`), and the config file holds only an opaque reference to the entry. The split means a config directory copied without the state root carries no readable credential. The write path has no OS keyring and no passphrase prompt, so this works the same on a desktop, over SSH, and in a container; it protects against another user and an accidental read, not against a process running as you. On the first start after upgrading from the old keyring backend, a local session reads the old OS keyring once and copies every config `secret_ref` the encrypted store is missing, leaving the old entries in place; an SSH session skips that read, because the keyring is what does not answer there. Run Rhema locally once, or set `RHEMA_IMPORT_KEYRING=1` when the keyring is reachable over SSH; `RHEMA_IMPORT_KEYRING=0` skips the read everywhere. If the store refuses, the key stays in the file itself, the historical fallback. If `secrets.key` is lost, the ciphertext cannot be opened; delete `secrets.age` and log in again. Logging in again replaces the entry; forgetting the instance deletes it. Environment variables still outrank everything stored.

### ChatGPT subscriptions

Run `/login`, choose **ChatGPT**, and sign in through OpenAI's browser OAuth flow, with PKCE and a loopback callback on port 1455 (1457 when 1455 is taken). The flow opens the browser and shows the link's host with two buttons: enter (or `o`) opens the link in the default browser, and `c` copies the full URL to the clipboard, so a long authorization query never has to be selected by hand. The callback captures the code, exchanges it, and stores the credential like any other login. The browser must reach the machine running rhema: over SSH, forward the callback port first with `ssh -L 1455:localhost:1455`. On a headless box, copy the link with `c` and open it on another machine with the same forward in place.

The flow is Sign in with ChatGPT for open-source clients: it starts a dynamic registration, captures the issued client id from the callback, and reuses it (plus the saved ID token as `id_token_hint`) on later sign-ins. One `urn:uuid:` host id covers the whole machine: the first completed sign-in writes it to `config.yaml`, and every later sign-in passes it back, whatever account or profile it uses. It signs and verifies the ID token against OpenAI's JWKS with RS256, and it refuses a grant that lacks `chatgpt.tokens.use.direct`, because that account cannot use its plan through the API. The stored credential is the token record (access, refresh, ID token, issued client id, issuer, subject, email, granted scopes, expiry). `CHATGPT_ACCESS_TOKEN` accepts a bare access token for scripted setups.

A refresh reloads the latest stored record under an exclusive lock, exchanges the refresh token, and writes the rotated access token, refresh token, expiry, and scopes back to `secrets.age` as one record before using it. Another process refreshing the same login waits on that lock and reuses the saved replacement, so a rotating refresh token survives restarts and concurrent runs. Forgetting the login captures the refresh token, clears the local credential, and revokes the renewable session at the `revocation_endpoint` from `https://auth.openai.com/.well-known/openid-configuration`. A network failure or `5xx` retries with backoff; if the revocation is not confirmed, a notice says so and points to ChatGPT Settings to disconnect the app, while the local tokens are already gone.

Turns run on the public Responses API (`https://api.openai.com/v1`), and the model picker lists the rows the API marks `visibility: list`. The bearer token authorizes the call; the adapter sends no workspace or client-attribution header. The picker shows OpenAI's published list prices, and the session meter prices usage at those rates; the subscription itself bills a flat fee.

### Mistral API

The add dialog offers **Mistral API** for a pay-as-you-go or plan API key from `console.mistral.ai`. The stored credential is an ordinary `MISTRAL_API_KEY`-shaped key, and turns run on `api.mistral.ai/v1`: the Responses API (`POST /v1/responses`, documented beside chat completions) by default, or the older chat-completions dialect the instance's `api: chat` pins back in.

`MISTRAL_API_KEY` serves the API row for scripted setups and outranks the stored key. A stored instance may name a base URL for a dedicated Mistral deployment; the picker lists the account's chat models with their context windows, vision capability, and published per-MTok prices.

A stored `mistral-vibe` instance still resolves its own key, and `MISTRAL_VIBE_API_KEY` still serves it, but the app no longer offers the Vibe sign-in.

### Fireworks.ai

The add dialog offers **Fireworks** for a Fireworks API key from `app.fireworks.ai/settings/users/api-keys`. `FIREWORKS_API_KEY` serves the row for scripted setups and outranks the stored key. Turns run on `api.fireworks.ai/inference/v1`: the Responses API (`POST /v1/responses`, with `store: false` so no conversation data is persisted server-side) by default, or the chat-completions dialect the instance's `api: chat` pins back in. A stored instance may name a base URL, such as `https://us.api.fireworks.ai/inference/v1` for a regional endpoint.

The picker reads the serverless catalog (`GET /v1/accounts/fireworks/models?filter=supports_serverless=true`) and keeps chat/tool-capable models, with their context windows and image-input capability; published per-MTok prices come from the shared model-facts catalog. Reasoning streams as thinking (`reasoning_content` on chat completions, reasoning summaries on Responses) and replays on assistant tool-call turns. Named thinking levels ride as `reasoning_effort` (`low`, `medium`, `high`, `max`; `minimal` maps to `low`). Prompt caching is automatic and the conversation id rides as `prompt_cache_key` on both request shapes.

### Strata

The Local/Custom group offers **Strata** beside **llama.cpp** for a local Strata server ([Niko1221/Strata](https://github.com/Niko1221/Strata/)). The add dialog asks for the server URL and then a bearer key, which may stay blank on an open server; blank URL keeps Strata's default `http://127.0.0.1:8080`. `STRATA_URL` and `STRATA_API_KEY` serve scripted setups and outrank the stored values.

The picker reads `/v1/models`, including Strata's configured aliases, context window (`max_model_len`/`context_length`/`meta.n_ctx`), answer cap (`limit.output`), and image-input capability; image-generation entries are left out. Turns stream through `/v1/chat/completions` with tool calls, `reasoning_content` streams as thinking and is replayed on assistant tool-call turns, and named thinking levels ride in `reasoning_effort` (`minimal`, `low`, `medium`, `high`, `max`). A listing without a context falls back to `/props`, like the llama.cpp adapter.

### QEngine

The Local/Custom group offers **QEngine** for a local QEngine server ([bpx03/QEngine](https://github.com/bpx03/QEngine)). The add dialog asks for the server URL and then a bearer key, which may stay blank because QEngine checks no key by default; the key is for a proxy in front of the server. Blank URL keeps QEngine's default `http://127.0.0.1:8080` (the Windows installer serves on `http://127.0.0.1:9292`). `QENGINE_URL` and `QENGINE_API_KEY` serve scripted setups and outrank the stored values.

The picker reads `/v1/models`, including the served model name, context window (`max_model_len`), answer cap (`max_output_tokens`), and image-input capability (`input_modalities`). Turns stream through `/v1/chat/completions` with tool calls, `reasoning_content` streams as thinking and is replayed on assistant tool-call turns, and named thinking levels ride in `reasoning_effort` (`minimal`, `low`, `medium`, `high`, `max`; QEngine maps them to its model families' levels). A listing without a context falls back to `/props`, like the llama.cpp adapter.

### SubQ Savant

The add dialog offers **SubQ API** for pay-as-you-go credit and **SubQ Subscription** for SubQ Explorer or Adventurer plans. Both store the same console API key and speak to `api.subq.ai/v1`: plans add credit to the same organization balance, so one adapter serves both. `SUBQ_API_KEY` serves the rows for scripted setups.

The picker lists only Savant models (`subq-savant-*`); Snap is SubQ's decision model and is filtered out. Savant always samples at temperature 1, so any other requested temperature is clamped to 1. Its reasoning arrives as an opaque encrypted `reasoning` string, is replayed unchanged on later assistant messages, and is never shown in the transcript.

### Vercel AI Gateway and Token Pass

The add dialog offers **Vercel AI Gateway** (metered) and **Vercel Token Pass** (subscription). Both store an AI Gateway API key and speak to `ai-gateway.vercel.sh/v1`, the OpenAI-compatible chat-completions surface, with model ids spelled `creator/model` (`zai/glm-5.3`). `AI_GATEWAY_API_KEY` serves both rows for scripted setups.

The gateway row lists the whole catalog and lets the gateway route and fail over freely; usage draws the team's credit balance. The Token Pass row lists the featured open-weight models only and pins every request to the pass's provider (`providerOptions.gateway.only`), so featured-model requests draw the monthly allowance while credit remains and fail with the gateway's own `429` (5-hour window) or `403` (monthly credit) once it runs out, never silently billing the credit balance. The footer and the Providers page show the plan's figure from `GET /v1/credits`: the credit balance on the metered route, the pass's remaining monthly credit in Token Pass mode.

### OpenCode Go

The add dialog offers **OpenCode Go** for a Go, Go Plus, or Go Teams subscription, and **OpenCode** for pay-as-you-go Console credit. Both store an OpenCode Console key and run on `opencode.ai/inference`: Go on `/go/openai/v1`, Console on `/openai/v1`. The instance keeps the key's route in `base_url`, and each conversation sends a stable `x-opencode-session` id so Go routing and prompt caching stay stable across a conversation.

On the Go route the footer shows the plan's shared allowance from `GET /inference/go/v1/usage`, the share left of each window in the form `5h 70% wk 0% mo 50%` (5-hour, weekly, monthly), refreshed after every turn. The Usage page of `/settings` repeats it. The Console route has no such endpoint and shows no allowance badge.

### Saved sessions

Every conversation checkpoints to disk as turns stream, through the same store ACP and `--save` use (`rhema-session-store-file`): one bare-JSON `Session` per file, written to a private temp file, fsynced, and renamed over the previous checkpoint. A crash mid-turn leaves the last committed boundary, never a half file. `/resume` lists the workspace's saved sessions from `<cache>/rhema/sessions/<encoded-workspace>/`, newest first, and shows each one's opening prompt, age and size. `ctrl-a` widens the list to every workspace, naming each row's workspace on its metadata line; `ctrl-a` again narrows it back. `--resume <file>` reopens a session by path from the command line. `--resume-or-new <file>` does the same and starts a fresh conversation at that path when nothing is there, which is what the terminal's program-resume record carries (see below): a restore must not turn into an error because the file is gone.

### Skills, sessions, etc.

Skills are folders holding a `SKILL.md` whose frontmatter `description` is the trigger the agent sees; an optional `license` line is shown (dimmed, under the description) in the Skills page of `/settings` and in the onboarding wizard. Drop one into `.rhema/skills/` in your workspace or `~/.config/rhema/skills/` for every workspace; project shadows global.

Rhema also reads the cross-agent directories `.agents/skills/` (in the workspace) and `~/.agents/skills/`. Thus, skills that you install with the [`skills` CLI](https://skills.sh) are available in rhema:

```
npx skills add <owner/repo>        # project: .agents/skills/
npx skills add <owner/repo> -g     # global: ~/.agents/skills/
```

A skill in a rhema directory hides a skill with the same name in an `.agents` directory. Rhema ignores a skill folder that is a symlink.

Rhema bundles two skills, `commit-message` and `unslop`, and seeds them into the global skills directory on start. A bundled skill you have edited is left alone, and a folder of the same name shadows it like any other. Toggle skills on and off from the Skills page (`enter`/`space`) or at onboarding; a switched-off skill's trigger leaves the system prompt but keeps its row, greyed, in the lists.

MCP servers live in the sandbox, not the host profile. The settings page edits `~/.config/rhema/mcp/config.json` inside the sandbox (the shared runtime root's `mcp/<target>/config.json` for mounted backends), and the prompt's `mcp` section is the standalone `mcp prompt` output. The model calls `mcp <server> --list`, `mcp <server> <tool> --flag value`, and the rest; no host bridge and no `rhema mcp` subcommand.

### Subagents

The agent always has one generic `subagent` tool. The model calls it with custom instructions in `prompt`, and the subagent runs as a fresh agent in the same workspace with its own conversation and the one generic `SUBAGENT.md` system prompt. There are no per-subagent definition files, names, or frontmatter.

The Subagents page of `/settings` sets:

- Maximum parallel subagents, from 1 to 32. Starts past the cap queue and begin when a slot frees.
- Default subagent model. Pick "Same as the session model" or a catalog model. A chosen model is stored per profile as `<namespace>/<model>` using the same instance namespace as the model picker (`opencode-go/deepseek-v4.1-flash`), and a call can still override it with its `model` argument.

When the agent delegates, the subagent runs its own conversation with the same workspace tools in the same workspace, its report lands in the conversation as the tool's result, and the status strip pins one live line for it while it works. Inner commands ask for approval exactly like the main agent's do, and the subagent's requests are bounded by the same transcript the main session uses. A long call folds its old history into the compaction block instead of re-sending a growing prompt. A subagent never spawns further subagents.

While a subagent works, the status strip pins a live line under the spinner, the robot badge, the job label and id, its phase (`thinking`, `running`, `writing output`), the context its current model call carries against its model's window, the cost of everything its calls have spent so far, and its age. Its transcript row reads as delegation too: the robot badge, then the task's first line. With the Nerd Font icon flavor the badge is the robot glyph; the plain flavor marks it with `@`.

### Decision models

The agent's shell has a `decide` function for the judgments a turn needs before it acts: is this message urgent, which team handles it, how severe is the bug. A decision model (TypeSafe's Jev, Cloudflare's Clef, or any of the forty-odd System One models OpenRouter routes to) answers such typed questions with calibrated probabilities in one pass and generates no text, so a question costs one short command instead of a reasoning turn. Three kinds: `noul` (the probability a yes/no statement is true), `choice` (one of the options you name, with a probability per option), `score` (a position on an ordered rubric):

```
decide noul "my order never arrived, I want a refund now" "Does the customer ask for a person?"
decide choice "my order never arrived" "Which team handles this" billing="Payments and refunds" logistics="Shipping"
decide score "checkout has failed for every customer for an hour" "Customer impact" None One-order Many-orders
decide < request.json          # several questions over one state, or a structured state
```

Each answer comes back as one line: the pick, the distribution in brackets, the confidence where the model reports one. `--json` (before the verb) prints the raw response. The function appears only when the profile has a provider; the prompt's `Decision models` section documents it then.

A profile holds any number of named decision instances under `decision:` and names the one `decide` asks (`instance`; unset, the first). There is no fallback from one vendor to another, and no flag picks another per call. Keys follow the same tiers as every other key (environment, secret store, stored literal):

```yaml
profiles:
  personal:
    decision:
      instance: jev                 # the default among instances
      instances:
        jev:
          provider: jev
          api_key: ...                # or secret_ref from the secret store
          model: jev-latest           # or jev-preview, a pinned version
        clef:
          provider: clef
          api_key: ...                # a Workers AI API token
          account_id: ...             # the account the model runs on
          model: clef-flash           # clef (27B, default) or clef-flash (9B)
        router:
          provider: openrouter         # the aggregator: one key to Jev, Clef and 40-odd others
          api_key: ...
          model: typesafe/jev-1.14     # any slug its catalog lists under output_modalities=decisions
```

A `base_url` on a Jev instance points the call at any server that speaks the same `/v1/systemone` wire (Ollaya, vLLM, SGLang, llama.cpp serving Clef or another open decision model). Without a `decision` section the environment serves: `TYPESAFE_API_KEY`, `CLOUDFLARE_AUTH_TOKEN` plus `CLOUDFLARE_ACCOUNT_ID`, or `OPENROUTER_API_KEY`, the first that resolves. A sandboxed session sends `decide` to a per-session host endpoint, so the keys stay on the host; HTTP sandboxes have no route to it yet. `specs/rhema-decision.md` is the design.

The **Decision models** page of `/settings` edits this section: the add row's dialog picks the kind (Jev, Clef, OpenRouter, or a custom Jev endpoint, which asks for the server's URL too), names the instance, and takes the key, which goes to the secret store as the Providers page's do; Clef also asks for its account id. Enter on a row makes it the default, `d` removes it with its secret-store entry. The model stays a file matter: each row shows what a blank asks, the kind's default.

### Where bash runs

The `bash` tool can run somewhere other than your host. The profile's `sandbox.kind` in `config.yaml` picks where, and `RHEMA_SANDBOX` overrides the stored kind the same way `RHEMA_PROVIDER` does. These backends are experimental. Their interfaces and config keys may still change. Five kinds:

- `local` (the default): commands run as your processes in the workspace, exactly as they always have.
- `docker`: commands run in a container with the workspace bind-mounted at its own path. rhema stands the container up on first use and keeps it between runs.
- `lxd`: commands run in an LXD instance, a container with the workspace disk-mounted 1:1, or a `--vm` with the tree attached, named by `sandbox.instance`, stood up on first use and kept between runs.
- `ecrou`: commands run in a microVM that boots for the length of the command and dies after it, the workspace shared in at its own path. One machine per command, nothing persists between them, and the isolation is a real kernel per command.
- `ssh`: commands run on a remote box named by `sandbox.host`, with nothing installed on the far end.

Your `SYSTEM.md` is copied into the sandbox at startup, and in the mount postures (`docker`, `lxd` containers) the discovered skills ride read-only mounts, the global skills directory alongside the workspace, so a skill you edit mid-session is the new text the next read sees; the seeded postures (`ssh`, `lxd` vms, `ecrou`) copy the skills in instead. Your keys, profiles, and session history stay on your host in every mode. On safety, plainly: `local` and the mount postures are process hygiene, not security boundaries. When the last rhema session using a rhema-created sandbox instance exits, the instance is stopped; an instance you named yourself in the profile is never stopped out from under you.

### Program resume (OSC 7577)

Rhema Code also tells the terminal how to bring this session back, following [Superlogical's program resume protocol](https://www.superlogical.com/rex/docs/build/program-resume): the record is the command `rhema --workspace <dir> --resume-or-new <session file>`, so a terminal that implements it (Rex) reopens the conversation after the emulator restarts instead of an empty prompt. The protocol is gated on the terminal setting `OSC7577_TOKEN`: where it is absent nothing is written at all, and a terminal that does not know the sequence ignores it anyway.

The record follows the conversation: `/clear`, a `/resume` onto another file, and the first checkpoint of a fresh session each re-report. A clean quit removes it, since you ended that session; a crash, a panic, a SIGHUP and a SIGTERM leave it standing, which is the exit it exists for. The `bash` tool, the local sandbox, and the startup probes also remove `OSC7577_TOKEN` from their children, so nothing the model runs can register a record the terminal would later run unattended.

### Program status (OSC 7501)

Rhema Code reports what it is doing to the terminal, following [Mitchell Hashimoto's program status protocol](https://mitchellh.com/writing/program-status-osc7501): `working` (naming the current tool; no progress percentage, a turn's length is nobody's guess) while a turn runs, `blocked` (permission or auth) when it needs you, `idle` at the prompt, and `done` or `error` when a `rhema run` one-shot finishes, so supporting terminals (Ghostty, and terminal UIs built on libghostty) can mark tab headers, session pickers, and agentic inboxes without scraping the screen. Terminals without support ignore the sequence; piped output stays byte-exact.

## Documentation

- `rhema onboard`: re-run the first-run wizard (profile, provider, model, colors, icons, skills).
- `/model [provider/model]`: pick the model the profile runs. With no argument it opens the settings' Models page; with one it switches straight to it.
- `/switch [provider/model]`: run this session on another model without writing the choice into the profile; the next launch returns to the stored model. With no argument it opens a picker over the catalog, and the pick rides the session alone.
- `/settings`: everything the wizard sets, plus profiles, appearance, subagents, usage, and about. The Models page lists the catalog as a table under the page's own cursor — model, price in and out, capabilities, and context, each under its own bold column title — typing filters it (the column titles stay, and a filter that matches nothing says `no match` in the rows' own column), Enter (or a click) makes the pick the profile's model, and the row in use says so; the Providers page lists the logins and their account usage; the Profiles page adds, removes, and switches profiles and cycles each one's name color; the Skills page toggles skills on and off and shows each one's license.
- `/update`: check the distribution channel and install the newest release in place. Rhema Code runs the same check at every start and puts a line under the banner when a newer release exists. The `/settings` sidebar lists the Update page only while one does, beside this build's version and the channel's, and its Update now row runs the same install; `rhema update` runs it outside the TUI.

## About

```
MIT License
Copyright (c) 2026 Valentin Haudiquet
```