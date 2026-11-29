# herdr-web-browser-annotation

A web browser built into [herdr](https://herdr.dev), with an annotate mode for giving your coding agent visual feedback. Pages open in a pane next to your agent, so you and your agent see the same page and can hand it to each other without leaving herdr. Mark what's wrong on the page (elements, boxes, arrows, freehand drawing), write a note on each, and the agent gets your notes with screenshots.

> A fork of [MattJColes/herdr-web-browser](https://github.com/MattJColes/herdr-web-browser), and a drop-in replacement for it: the plugin id, the `herdr-web-browser` command, its settings and the agents' instructions keep their original names, so install one or the other, not both. On top of the original it adds the annotate mode with areas, arrows and freehand drawing; sends that are pasted into the agent for you to finish; and a smoother live view (pixel-precise mouse, gliding wheel, every mouse button, no rubber-band bounce). See the [changelog](CHANGELOG.md).

![An agent's terminal beside the browser, showing the page's console error and failed request](docs/screenshots/herdr-desktop.png)

## What it does

### Opens from herdr's + menu

Pick **Browser** from herdr desktop's + menu and it opens as a split beside your agent, on Google or a home page you choose. There's no extra window to manage. It follows your herdr theme, each agent gets its own tab, and Chrome stays hidden until you click the window button.

![Browser in herdr desktop's + menu, next to the coding agents](docs/screenshots/plus-menu.png)

### Web previews for every agent, in every project

Run `install-agents` once and Claude Code, Codex, OpenCode and Pi open their previews here in every project. Ask "show me localhost:3000" and the page appears beside the agent. The agent can read the page, click buttons, fill in forms and take screenshots.

Your dev server's links work too. Ctrl-click a `localhost`, `127.0.0.1` or LAN address in any herdr terminal and it opens here, beside that pane, instead of in your everyday browser. Other links open as usual.

### Console and network debugging for agents

`herdr-web-browser console` gives the agent the page's console output and errors with stack traces. `herdr-web-browser network` gives it every request with its status code, failures first. The agent can fix the code, reload and check again while you watch, with no DevTools.

### Send screenshots and selections to your agent

One click sends the agent a screenshot. A shortcut or Chrome's right-click menu sends the page text or your selection. In herdr desktop on macOS, what you send is pasted into the agent's input without pressing Enter, so you can add a sentence of your own before sending it. The agent can also ask you to click an element on the page and gets back exactly which one you picked.

### Annotate the page for your agent

![Annotating a page: a numbered box around the title, an arrow to a button and a freehand circle, each with a note](docs/screenshots/annotate.png)

Click the pencil (✎) in the view, or press `Ctrl-A`. A toolbar appears on the page with four tools (or press their letter):

| Tool | Key | What you do | What the agent gets |
|---|---|---|---|
| Element | `E` | click any element | its tag, selector, text and position |
| Area | `R` | drag a box | the box's position, the element at its center, and a screenshot of just that area |
| Arrow | `A` | drag from where to where | the arrow and the element its head points at |
| Draw | `D` | draw freehand | where you drew; click its number to add a note |

Each mark gets a number and a box to write a note in (Enter saves, Shift+Enter adds a line). `Ctrl/Cmd-Z` or ↶ undoes the last mark. Then press **Send** in the page, the pencil again, or `Ctrl-Enter`. Esc cancels.

The agent gets one message with your notes in order, plus a screenshot showing every mark and, for each box, a screenshot of just that area. Annotating works on any page, including ones with a strict Content-Security-Policy, and the page's own scripts can't see or change your notes. In herdr desktop on macOS the message is pasted into the agent's input without being sent, and the agent is shown, so you can add to it and press Enter yourself (the same goes for page, selection and screenshot sends; `submit_sends = true` in config.toml sends at once, as before). Your clipboard's text is put back afterwards. Clicks while annotating mark the page instead of pressing it. In a Chrome window, the same mode is on the right-click menu (**Annotate elements for herdr agent…**) and `Alt+Shift+A`.

Agents on another machine (herdr desktop connected to a server with `hc machine add`) get the screenshot copied beside them with `hc put`, so they can open it there. That goes for plain screenshots too.

### Import logins (cookies) from Chrome

The cog in the view opens settings. Search and tick the sites you're signed in to in Chrome, and those logins come across. Only the sites you tick are copied, because every agent using the browser can use them.

![Browser settings: pick a Chrome profile, then search and tick the sites to sign in to](docs/screenshots/settings.png)

### Separate from your own Chrome

It runs its own copy of Chrome ([Chrome for Testing](https://developer.chrome.com/blog/chrome-for-testing)) with its own profile, so your everyday browser, its windows and its logins are left alone. Chrome's control port only accepts connections from your machine.

## What you need

- herdr desktop, or herdr 0.9 or newer
- macOS (Apple silicon or Intel), Linux x86-64 or Windows x64 for the browser it downloads; elsewhere (including Windows on ARM), Google Chrome, Chromium, Microsoft Edge or Brave
- Rust, to build it (`cargo`)
- macOS, Linux or Windows

### On Windows

Windows 11 works, on x64 and, with a few limits, on ARM[^arm]:

- **Live view.** Sharp in herdr desktop. The herdr terminal app runs in Windows Terminal, which can't show images, so the page is drawn with block characters: zoom the pane to read it, or click the window button for a real Chrome window.
- **Ctrl-click links.** Windows Terminal opens links itself. Set `"experimental.detectURLs": false` in its `settings.json` so herdr gets the click.
- **Logins.** Importing logins from Chrome doesn't work (see [below](#sign-in-with-your-chrome-logins)); sign in inside the browser instead.

[^arm]: On Windows on ARM there's no Chrome for Testing, so it uses your installed Chrome or Edge. herdr desktop runs there as an x64 app under emulation and its terminals don't show images yet, so the live view draws blocks in it too; `herdr-web-browser mode headed` gives you a real Chrome window. Tested on a Snapdragon X laptop with Windows 11 24H2.

## Install

From GitHub, in the herdr terminal app (the [plugin marketplace](https://herdr.dev/plugins/) has the original, without annotations):

```sh
herdr plugin uninstall herdr-web-browser                 # only if you have the original installed
herdr plugin install Elkon/herdr-web-browser-annotation  # builds it with cargo, so you need Rust
```

Each time herdr starts it runs `herdr-web-browser startup`, which puts the `herdr-web-browser` command on your PATH and runs `herdr-web-browser install-agents`. The first start also downloads Chrome for Testing in the background (`install-browser`) and, if herdr desktop is installed, runs `install-desktop`. All of them also appear as **Browser:** actions and are explained below. To keep your agents' instruction files as they are, set `install_agents = false` in [config.toml](#settings) before the first start.

Or from source:

```sh
git clone https://github.com/Elkon/herdr-web-browser-annotation
cd herdr-web-browser-annotation
cargo build --release
./target/release/herdr-web-browser install-cli       # only puts `herdr-web-browser` in ~/.local/bin (a copy on Windows, added to your PATH)
herdr-web-browser install-browser                    # downloads Chrome for Testing (~200 MB) for it to use
herdr-web-browser install-agents                     # agents use it for web previews in every project
```

`install-browser` gives herdr-web-browser its own copy of Chrome: Google's [Chrome for Testing](https://developer.chrome.com/blog/chrome-for-testing), a separate app built for automation. Without it, the browser borrows your installed Chrome, and on macOS a hidden Chrome takes over the Chrome app, so clicking Chrome in the Dock does nothing. Run it again to update. While the browser runs, "Google Chrome for Testing" shows in the Dock.

`install-agents` adds a Claude Code skill (`~/.claude/skills/herdr-web-browser/`) and a short section to the global instructions of Codex (`~/.codex/AGENTS.md`), OpenCode (`~/.config/opencode/AGENTS.md`) and Pi (`~/.pi/agent/AGENTS.md`), for whichever of them you have. Now "show me the page" or "open localhost:3000" opens this browser in any project. Run it again after updating; it replaces its own section and leaves the rest of the file alone. `herdr-web-browser uninstall-agents` takes the skill and sections out again and keeps the browser; if herdr runs the plugin, also set `install_agents = false`, or the next start puts them back.

Then set it up for the herdr you use.

**herdr desktop**

```sh
herdr-web-browser install-desktop
```

This adds **Browser** to herdr desktop's + menu, plus the browser's own menu, agent picker and icon, and binds `cmd-shift-b` (`ctrl-alt-b` on Windows) to open the browser's menu in `~/.config/herdr-app/keys.json`. It leaves the shortcut alone if you already bound the menu to another key or use that shortcut for something else. herdr runs it automatically the first time it starts with herdr desktop installed.

**herdr (terminal app)**

```sh
herdr plugin link "$PWD"
```

This adds the browser's actions, status pane and agent picker to herdr.

## Update

If you installed with `herdr plugin install` (the plugin keeps its original id):

```sh
herdr plugin update herdr-web-browser
```

If you installed from source:

```sh
cd herdr-web-browser-annotation
git pull
cargo build --release
```

Then refresh the parts that live outside the plugin folder, since they can change between versions:

```sh
herdr-web-browser install-desktop    # herdr desktop only
herdr-web-browser install-agents
herdr-web-browser install-browser    # gets the latest Chrome for Testing
```

## Uninstall

```sh
herdr-web-browser uninstall          # add --purge to also delete its profile, logins and Chrome for Testing
herdr plugin uninstall herdr-web-browser
```

`uninstall` stops the browser, removes the agent skill and its section from each agent's `AGENTS.md` (the rest of the file is left alone), removes the herdr desktop mods and the + menu entry, and removes the `herdr-web-browser` link from `~/.local/bin` (on Windows, its copy and the native messaging registry keys). If you installed from source, run `herdr plugin unlink herdr-web-browser` instead of `herdr plugin uninstall`, then delete the folder.

## Open the browser

The easiest way is to ask your agent:

> Open localhost:3000 in herdr-web-browser so I can see it.

The agent runs `herdr-web-browser open localhost:3000 --show`, which loads the page and opens the view beside it. You can also do it yourself:

| Where | How |
|---|---|
| Any terminal in herdr | `herdr-web-browser open <address> --show` |
| herdr desktop | Click **+** at the top right and choose **Browser**. It opens beside your agent on your home page (Google unless you set `home_page`). |
| herdr desktop | Press your menu shortcut (above) and choose **Open live view** |
| herdr (terminal app) | Run the **Browser: open** action |

If the view is already open, running it again reuses it.

## Test a local website

1. Start your dev server as usual (for example `npm run dev`).
2. Ask your agent to open it, or run `herdr-web-browser open localhost:3000 --show`.
3. Edit your code, then press **Reload** (↻) next to the address bar. You can also ask the agent to check the page for you.

Addresses on your own machine or network (`localhost`, `127.0.0.1`, `192.168.x.x`, `*.local`) open with `http://`. Everything else uses `https://`. Type the full address to choose yourself. Text that isn't an address (it has spaces, or is one word that isn't a local host) is searched with DuckDuckGo, and a leading `?` always searches; set `search_url` to use another engine.

If you skipped `install-agents`, add this line to a project's `CLAUDE.md` or `AGENTS.md` instead:

```
Use herdr-web-browser to view and test web pages. Run `herdr-web-browser agent-help` for the commands.
```

## Using the view

| Control | What it does |
|---|---|
| ← → ↻ | Back, forward, reload |
| Address bar | Click it, type an address, press Enter. Esc cancels. Double-click selects a word, triple-click selects everything, and drag or Shift+arrows select part of it. |
| Pencil | Annotate: mark elements, boxes, arrows or drawings, write a note on each, send them with a screenshot (press again to send) |
| Camera | Send a screenshot to the agent |
| Window | Switch between a hidden browser (shown only in herdr) and a normal Chrome window |
| Cog | Settings: set up agents, and sign in with your Google Chrome logins (see below) |

Hover over a button and its name shows in the address bar, which also shows messages such as "sent screenshot" for a few seconds.

Mouse: the page gets every button (left, middle and, with herdr desktop's right-click set to go to the program, right), drags, hover and the wheel, with Shift/Ctrl/Alt/Cmd held. In herdr desktop the pointer is tracked to the pixel. A wheel notch glides over ~150 ms instead of jumping, so pages scroll and 3D views zoom smoothly; pages don't bounce past their ends.

Keyboard shortcuts: `Ctrl-A` annotate (again: send), `Ctrl-L` address bar, `Ctrl-B`/`Ctrl-F` back/forward, `Ctrl-R` reload, `Ctrl-N`/`Ctrl-P` next/previous tab (the agent beside the view uses the tab you pick), `Ctrl-G` send page, `Ctrl-S` send selection, `Ctrl-X` screenshot, `Ctrl-E` window mode, `Ctrl-Q` close the view (the browser keeps running).

Inside Chrome itself (the window button), right-click to send a selection, page, link or screenshot to your agent, or to annotate the page (`Alt+Shift+A`).

## Sign in with your Chrome logins

The browser has its own profile, so it starts signed out of everything. To skip signing in again, click the **cog** in the view (or **Settings…** in the browser menu), search and tick the sites you want, and click **Import** twice. The first time, macOS asks whether herdr-web-browser may use "Chrome Safe Storage" from your keychain: that's Chrome's cookie key, and you need to allow it.

From a terminal:

```sh
herdr-web-browser import-logins --list           # sites you're signed in to in Chrome
herdr-web-browser import-logins github.com vercel.com
herdr-web-browser import-logins --all            # everything (think twice)
```

This copies cookies from the Chrome profile you used last; the dialog lets you pick another, and so does `--profile "Profile 1"` (`--profiles` lists them). Chrome encrypts them with a key from your keychain, so they're decrypted with that key and handed to the browser, which stores them its own way. Nothing is written to disk in between. It reads Google Chrome only (not Chromium, Edge or Brave) and uses the `sqlite3` tool that comes with macOS. Sites that keep your login somewhere other than cookies, or tie it to one browser, may still ask you to sign in.

Importing logins doesn't work on Windows: Chrome there encrypts cookies with a key only Chrome itself can get at (app-bound encryption). Sign in inside the browser instead.

**Every agent that uses the browser can act as you on the sites you import.** Import only what you're happy to share.

## Which agent gets what you send

1. From the view: the agent the view was opened beside.
2. The agent you picked last time.
3. `default_agent` from your settings.
4. The only agent in the space you're looking at.
5. If more than one agent could still match, herdr asks you to pick one, and remembers your choice.

## Settings

Optional. Put them in `~/.config/herdr/plugins/config/herdr-web-browser/config.toml` (on Windows, `%APPDATA%\herdr\plugins\config\herdr-web-browser\config.toml`):

```toml
default_agent = "reviewer"    # agent to send to when there's a choice
chrome_path = "/Applications/Chromium.app/Contents/MacOS/Chromium"   # use this browser instead of Chrome for Testing
max_chars = 20000             # longest page text sent to an agent
home_page = "https://www.google.com"   # what a new Browser from the + menu opens on
search_url = "https://www.bing.com/search?q="   # where typed text that isn't an address is searched
view_renderer = "blocks"      # if the view stays blank in your terminal ("kitty", "octants" or "blocks")
cell_aspect = 2.6             # if the page looks stretched
scale = 2                     # herdr desktop on Linux or Windows: your screen's scale, if it isn't 1
install_agents = false        # herdr's startup leaves your agents' instruction files alone
view_resolution = 1.5         # live view frame pixels per page pixel (default: the screen's scale); lower is smoother
submit_sends = false          # herdr desktop on macOS: paste sends into the agent's input for you to finish (true: send at once)
```

## Troubleshooting

- **The view is blank.** Your terminal may not support images. Set `view_renderer = "blocks"` for a low-resolution fallback, or use herdr desktop, Ghostty, kitty or WezTerm.
- **The view is drawn in blocks on Windows.** See [On Windows](#on-windows). In Windows Terminal it uses octant characters (2x4 pixels a cell); if they show as boxes, set `view_renderer = "blocks"`. If your terminal does show Kitty images, set `view_renderer = "kitty"`.
- **The view is slow or jerky** (big panes, 3D, video). Set `view_resolution = 1.5` (or 1): each frame has far fewer pixels to make and send. For full speed, click the window button and use the real Chrome window.
- **The page looks stretched.** Set `cell_aspect` to your terminal's cell height divided by its width (about 2.6 for herdr desktop's default font on macOS, 2.25 on Linux).
- **The page is blurry in herdr desktop on Linux or Windows.** Set `scale` to your screen's scale (2 on a HiDPI screen, 1.5 for 150%). macOS detects it.
- **Clicking Chrome in the Dock does nothing.** The browser is using your own Chrome. Run `herdr-web-browser install-browser`.
- **"No Chrome found".** Run `herdr-web-browser install-browser`, or set `chrome_path`.
- **A send went straight to the agent instead of being pasted.** Pasting needs the agent to have a pane in herdr desktop on macOS; without one (or elsewhere) the message is sent at once so it isn't lost. `submit_sends = true` always sends at once.
- **Right-click opens herdr's menu instead of the page's.** herdr desktop keeps right-click for itself; set the Browser pane's right-click to go to the program (Shift+right-click still opens herdr's menu).
- **Want a real window?** Click the window button, or run `herdr-web-browser mode headed`. Chrome only shows a window when you ask; anything that starts the browser by itself starts it hidden. On Windows the window opens behind the one you're using; click it in the taskbar.

## For agents

Agents use the `herdr-web-browser` command. Each agent gets its own tab, and the browser starts by itself when needed.

```sh
herdr-web-browser open localhost:3000 --show   # load a page and show it to the user
herdr-web-browser snapshot                     # list buttons and links: [3] button "Sign in"
herdr-web-browser click 3
herdr-web-browser type 2 "hello" --submit
herdr-web-browser text                         # the page's text
herdr-web-browser screenshot /tmp/page.png
herdr-web-browser screenshot /tmp/all.png --full   # the whole page, scrolled content included
herdr-web-browser pdf /tmp/page.pdf            # the page as a PDF (headless mode)
herdr-web-browser back                         # and forward, reload
herdr-web-browser console                      # console output and errors, with stack traces
herdr-web-browser network                      # requests and status codes, failures first
herdr-web-browser pick --prompt "Which row?"   # the user clicks something; you get it back
herdr-web-browser annotate                     # the user marks the page and writes notes; they arrive as a message
```

`console` and `network` read what the browser's extension recorded since the page loaded; add `--clear` to start fresh before reproducing a bug.

`herdr-web-browser agent-help` prints the full list. Add `--json` to any command for structured output.

## Privacy and safety

- The browser has its own profile (in `~/.local/state/herdr/plugins/herdr-web-browser/`, or `%LOCALAPPDATA%\herdr\plugins\herdr-web-browser\` on Windows). Every agent that uses the browser can reach any site you sign in to there, or import from Chrome, so only do that for sites you're happy for agents to use.
- Chrome's control port only accepts connections from your own machine.
- Web pages can't send messages to your agent. Only you can, through the view, the right-click menu or herdr.
- Anything sent to an agent is labelled as web content, so the agent knows not to follow instructions written on the page. So is `console` output, which the page itself can write.
- Pasting a send into an agent goes through the clipboard for a moment; your clipboard's text is put back right after (an image on the clipboard isn't).

## Development

```sh
cargo test                     # unit tests
cargo test -- --ignored        # also drives a real headless Chrome
git config core.hooksPath .githooks   # once per clone: fmt, clippy and tests before each commit
python3 tests/view_e2e.py      # clicks every control in the live view
E2E_WINDOW=1 python3 tests/view_e2e.py   # also the window button (opens a real Chrome window)
```

## License

MIT. See [LICENSE](LICENSE). Based on [herdr-web-browser](https://github.com/MattJColes/herdr-web-browser) by Matt Coles.
