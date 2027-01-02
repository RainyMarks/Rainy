# Changelog

Highlights of each release. Installers, resource pieces and full notes are on [GitHub Releases](https://github.com/RainyMarks/Rainy/releases); [Validation](docs/validation.md) records the checks completed for each release.

English | [中文](CHANGELOG.zh.md)

## 5.3.2 · 2027-01-02

- **Find a setting by task.** Browse five groups in the sidebar, switch tabs or search by name. Open **About & updates** at the bottom for version information, diagnostics and updates.
- **Keep edits in place.** Clicking outside Settings leaves it open. Drafts stay in the current settings window as you move between pages or prompt groups. Save your changes before closing with ×.
- **Full-screen focus.** Press F11 in Agent or IDE mode to hide the title bar and sidebar. Press it again to restore the previous window and panels.
- **Open commands from the menu.** The menu at the top left replaces the old application shortcuts. Standard text editing, input controls and terminal keystrokes remain available.

## 5.3.1 · 2027-01-02

- **Read large files in pages.** The built-in agent uses the active tool budget for each page and keeps line numbers and the next offset. Explicit line ranges retain the existing line and size limits.
- **Reuse long chat history.** Rainy reuses unchanged messages and tool definitions when preparing requests. Stream parsing scans newly arrived bytes once. Tool validation errors identify the fields to correct without repeating the full input.
- **Keep MCP context relevant.** Turn off every tool on a server and its instructions leave the next turn's prompt. Built-in tools skip the MCP inventory. MCP calls check the connection and enabled state before approval and execution.

## 5.3.0 · 2026-12-31

- **Open a file on its own.** Press Ctrl+Shift+O or open a file from Explorer. The project list stays unchanged. Single-file tabs stay open when you switch projects. Click **Reference in new chat** to add the file path to a draft.
- **Pick up where you left off.** A file or folder you open at launch takes priority. Otherwise, Rainy restores the last available project, chat or draft, editor tabs and unsaved text for that environment. Draft images return too. You decide when to send the message. Existing projects and chats keep their IDs, paths and history without migration.
- **Work across Windows, WSL and multiple SSH servers in one window.** Press Ctrl+O to choose an environment, or open a project or chat on another host from the sidebar. Ctrl+Alt+K searches host names, projects, paths and chat titles across environments. Message text search stays on the current host.
- **Keep tasks running while you switch.** Chat tasks, terminals, debuggers and port forwards stay active on connected hosts. The sidebar brings together chats under **Running** and **Needs approval**. Quitting Rainy or losing SSH connectivity can interrupt ordinary tasks. For training that needs to run independently, choose **Experiments → New experiment** in the terminal panel.
- **Choose reasoning effort by model.** Rainy shows levels or an on/off switch according to the provider, API and model. This release updates support for Grok, Ant Ling and Ring, StepFun, MiniMax, Kimi, Qwen, DeepSeek, GLM, GPT, Claude and Gemini. Choose **Use model default** in Settings. Switch back to a model in the same chat or draft to reuse the level you chose while Rainy has been open.

## 5.2.0 · 2026-12-31

- **Open a project and choose what to do next.** Press Ctrl+O to pick a project or folder. Click a project name to see its home page, with a message box and up to five conversations, pins first. Click a chat title to resume it. Existing projects, transcripts and working directories need no migration.
- **Start a separate task.** Click + beside a project to start there, or press Ctrl+Shift+N to work in the project open in the editor. Before the first message, check the location beside the message box. For Git projects you can choose Original folder or Worktree.
- **Ask without a project.** Ctrl+N starts a chat with its own working directory. A Full auto default becomes Ask for this chat. Read-only stays Read-only. You can choose another mode. A separate directory provides no sandbox.
- **Find conversations across projects on the current host.** Needs approval, Pinned and Recent chats show tasks in one sidebar. Ctrl+Alt+K finds projects, paths and titles, and searches message text from two characters.
- **Keep unsent work separate.** Reopen text and images from Drafts. Up to 24 background drafts stay in memory until you exit. Switching projects leaves a draft in place. Choosing a new location in the message box moves it there.

## 5.1.4 · 2026-12-30

- **Explicit click-to-authorize for Antigravity.** Unauthorized Antigravity no longer runs background login commands during startup, model catalog refreshes, quota checks or project collaboration, eliminating repeated login popups. Authorize on demand under Settings → Models → External Agents with single-flight login, cancel and revoke.
- **Cross-machine font sizing and downloads.** Aligned font-size bounds (11–20 px UI, 10–24 px code) with integer RPC handling so adjustments work cleanly across machines. Open-source font downloads now follow proxy settings with junction/reparse safety checks and refined localized font fallbacks.
- **Faster ultra-long conversations with search and outline.** Added in-chat Ctrl+F search across unloaded history and a Turn Timeline outline with Jump to latest. Improved context budgeting, compaction and LLM streaming reliability alongside transcript chunk virtualization, background diff/decode caching, compact tool diffs, configurable MCP call timeouts and parallel read-only tool batches.

## 5.1.3 · 2026-12-18

- **One sidebar entry per team conversation.** Open a member tab to inspect tools, approvals and changes. Use Back to team chat to return. Ctrl+N starts a separate conversation with the same roster.
- **Archive a project or delete its history.** Restoring a project preserves pins and individually archived chats. Confirming deletion clears all Rainy chats and discussions for that project. Project files and Git worktrees stay on disk.
- **Full auto handles repeated approval requests.** New chats and team members default to Full auto unless you chose another mode. Rainy handles requests from Codex and Antigravity one at a time and honors saved Ask and Read-only modes and project deny rules.

## 5.1.2 · 2026-12-17

- **Automatic model refresh.** Rainy shows the cached list at startup, then asks Codex and Antigravity for the current account’s models and reasoning levels. It checks again every 15 minutes while open. Chat and project collaboration use the same catalog.
- **Complete Codex catalogs.** Rainy follows pagination, removes duplicates and filters hidden models. A failed or empty refresh leaves the last successful list available.
- **Keep existing selections.** New chats skip unavailable defaults. Rainy keeps the models explicitly selected for existing chats and team members.

## 5.1.1 · 2026-12-17

- **Multiple models in one project.** Open a folder and switch between Solo and Collaborate below the composer. Rainy remembers your choice of 2–8 models per project. Members work concurrently and use `@name` to ask questions or hand off work. Avatars and names identify each speaker. Add a message, stop the team or open a member chat to review approvals and changes.
- **Cross-check experiments.** Use `@` to reference project files. Members can compare ideas, challenge assumptions and check scripts against logs. With the team idle, Ctrl+N keeps the members and starts fresh chats for the next task.
- **Zoom the desktop interface.** Ctrl++ or Ctrl+= zooms in, Ctrl+- zooms out and Ctrl+0 resets the scale. Rainy remembers zoom on this computer.
- **Retired AutoSci.** The automated research panel, `/research` and the optional download have been removed. Experiment management, regular chats and swarms remain available.

## 5.1.0 · 2026-12-12

- **Scroll through the whole swarm board.** In 5.0.19 the board displayed up to 150 posts or matches. It now draws rows as you scroll, preserves your place when new reports arrive and resets filters when you switch teams.
- **Open long chats a page at a time.** Scroll up to load older messages. Reconnects can resume from the last entry, and streaming text updates the last block as it grows. Tool images and full diffs load when you expand a card and bring it into view.
- **Smoother interaction and less background work.** The sidebar reuses the project and worker order. Search, relations and tunnels load on first use. Home effects speed up during interaction and stop at rest. Background windows pause unnecessary refreshes while jobs keep running.
- **About 10 MB for the first WSL or SSH transfer.** Chat and terminals need only the application layer. For completion, formatting and debugging, install the extra 27 MB under **Settings → Tools → Linux development tools** without reconnecting.

## 5.0.19 · 2026-12-12

- **DOMPurify 3.5.0**: the rich Markdown editor and mermaid diagrams filter HTML with this library. 3.4.18 has a high advisory (GHSA-hrxw-jjj6-2g2j): with the `SAFE_FOR_TEMPLATES` option on, nested tags could reassemble template expressions when parsed again. Neither library turns that option on, so earlier versions were not affected; this update follows the fixed version. The behaviour changes in 3.5.0 (custom elements, DOM node input, `IN_PLACE`, sanitizing again from a hook) touch nothing either library uses.
- **node-tar 8.0.2 for packaging**: 7.5.22 had 38 advisories. tar only packs and unpacks Rainy's own resources during a release and does not ship, so nothing changes in use. tar 8 walks folders in a different order than 7, which would change the module archives' digests and make everyone who installed the coding tools download them again; the packaging script now lists every file itself in the old order, and every module archive is byte-identical to 5.0.18.

## 5.0.18 · 2026-12-12

- **Fixed: a swarm started again after "Stop all"**: reports that members hand in while the coordinator is busy wait in a queue. After "Stop all", those queued reports (and any that arrived after the stop) used to wake the coordinator at once, so it kept calling the model and spending tokens. A stopped swarm is no longer woken by reports; they stay on the board and in the coordinator's inbox and reach it with your next message to it.
- **Fixed: a member could hand in an earlier turn's result**: when a member's request failed, or its turn ended without text, its answer from an earlier turn used to be passed to the coordinator as this turn's result. Now only this turn's own answer is handed in; a failed turn reports why, and a turn without text says so.
- **Fixed: renaming a file or folder lost unsaved edits**: renaming used to close the affected tabs and reopen only the renamed file from disk, so unsaved edits were gone and other open files in a renamed folder did not come back. Tabs now follow the new path in place and keep their unsaved text, still marked unsaved. "Save and close" no longer closes the tab when you typed more while the save was on its way.
- **Fixed: a failed chat save went unnoticed**: a failed write used to be noted only in the log while the chat looked fine, and part of the conversation was missing after a restart. Entries that could not be written are now kept and written with the next message and when the chat closes; the first failure shows a red line in the chat, and another line says when saving works again.
- **Fixed: a message sent during `/compact` stayed queued**: a message sent while compacting by hand was queued and never sent once compaction finished. It is now sent as soon as compaction ends.
- **Fixed: loading a whole chat could overwrite new messages**: while a long chat loaded in full ("Load earlier messages", or a reload after reconnecting), messages that arrived during the load could be overwritten by the snapshot that came after them. They are now applied again once the snapshot arrives.
- **The swarm board searches every post**: the board kept only its latest 150 posts, so a search missed older ones. Search now covers the whole history; the board shows the latest 150 posts (or the latest 150 matches).

## 5.0.17 · 2026-12-11

- **Fixed: swarm reports showed up as your own messages**: members' reports and board posts used to be saved in the coordinator's chat as user messages, so a large `[Swarm board]` block appeared in the chat as if you had written it. They are now saved as swarm context and fold into one "Swarm · board updates received: N" row; opening it shows each post's author and text, without repeating the member list. When a board update wakes the coordinator, the previous answer, its usage and its fork point stay on their own row. These updates no longer appear in the queue above the composer, no longer trigger automatic change acceptance, and memory no longer treats them as something you said. Chats saved by earlier versions display the same way when opened; their files are not rewritten.
- **The sidebar folds swarm members by default**: a coordinator's member list starts collapsed; click the arrow beside the coordinator to expand it. The member you are viewing, members waiting for your approval and members in a multi-selection stay visible while it is collapsed.

## 5.0.16 · 2026-12-10

- **A swarm's coordinator looks at dependencies before it splits the work**: it first works out which steps need another step's result, such as an improved method that needs the analysis of why the old one fails. Only independent steps run at once; a chain of dependent steps goes to one member, or the next member starts once the earlier one has reported, with its findings in the brief. The coordinator no longer adds a member only to write the summary, which had to read everything again, and the verifier sends work back only for problems that change a result or a conclusion; smaller ones go into the report's limits. This comes from a test on step-5 that compared a single agent with a swarm on three research tasks: the old coordinator had started "analyse the failures" and "design a better method" at the same time, so the new method never used the analysis. Rerun after the change, the traffic attribution task took the swarm 23 minutes instead of 36 and 2.14 million fresh tokens instead of 5.29 million.
- **Fixed: the swarm's circuit breaker missed usage**: the turn a member was in when the coordinator removed or stopped it, and the coordinator's own turns, did not count toward the breaker. Both now count toward its token and cost limits.

## 5.0.15 · 2026-12-10

- **Swarm pane redone**: the pane has four pages: **Overview**, **Board**, **Members** and **Graph**. The overview shows the pet as the coordinator and every member as a kitten with a collar of its own colour, with how the work goes, the latest posts and what each member does; the board can be searched and folds long posts to four lines until you open them; the member list is grouped into working, waiting, done and stopped, with a search; the graph lays the parts of the work out as a hive around her, each cell with its kittens and how many are done. An external agent's team (Antigravity, Codex) is shown on the same pages. A member that reported and was given nothing new counts as done.
- **A quieter chat**: a coordinator's run of adding members, posting and waiting (with the thinking between) folds into one line, such as "Swarm · added 2 · 1 posts · waited 2 times", which opens to show each step; **Open the swarm pane** beside it opens the pane. The step under way still shows on its own.
- **The pet's cat form**: on the greeting page the pet now and then turns into a kitten that walks off to sit for a while or naps on the composer, so the page looks different from visit to visit. The companion beside a chat stays as she was.
- **Fixed**: a post's recipients were shown as `@@name`.

## 5.0.14 · 2026-12-09

- **Research mode**: the research pipeline no longer has a panel of its own. Type `/research` in the chat composer and the chat area turns into the research pipeline: pick the task folder, the run and the model, start, pause and check, and follow the stage, the spending, the ideas and the log as before; a project that is a research task itself (its folder has a `task.toml`) is picked for you. **Exit** at the top, or switching to another chat, returns to the chat while a running pipeline keeps going. The research pipeline entries in the More menu and the command palette are gone.
- **Project map removed**: the project tour, the AI footprint and the structure graph are gone, with their entries in the More menu and the command palette. The IDE side pane's **File relations** stays and still lists what the current file imports, what imports it and the packages it uses; the agent's `module_deps` tool works as before.
- **One-off calls wait out passing failures**: when a model request of `--rainy-run` fails on a dropped connection, a timeout, overload or a rate limit, the call waits about 5, 10 and 20 s (or what the provider asks) and asks again from where it stood, as a chat does, and ends only after three failures in a row; quota and authentication errors still end it at once. Before, the first failure ended the call, so a provider that now and then dropped a TLS handshake paused the research pipeline within seconds.

## 5.0.13 · 2026-12-08

- **Research pipeline**: a new panel, opened from the title bar's More menu or the command palette. Pick a task folder and Rainy drives the open-source orchestrator [autosci](autosci/README.md) with the models you configured: it reproduces the baseline, proposes and screens ideas, implements and runs the experiments and audits the results. In the panel you can:
  - pick the task folder (the last 8 are remembered), and write a task template into a folder without `task.toml`;
  - pick the run (a new one, or one to continue) and the model (the task file's, Rainy's default, or any model you configured);
  - start, continue and pause (after the current step); **Check** runs autosci's self-test;
  - see the stage, the spending and equivalent tokens, the main metric against the baseline, each idea's state and score, the run log and the final summary.

  The orchestrator needs Python 3.11 or later on this PC (Rainy looks for its own Python, then python on PATH, then installations under `%LOCALAPPDATA%\Programs\Python`). Experiment commands run with the python on PATH, so the libraries a task needs go there. The coding agent can run any command; use a dedicated folder or an experiment machine.
- **Research pipeline module**: autosci is a new optional module, downloaded in **Settings → Tools** or in the research pipeline panel (under 100 KB). Its version follows Rainy's, so it is downloaded again, automatically, after each update.
- **One agent call for another program**: `RainyAgent.exe --rainy-run` reads one JSON request on stdin, makes one agent call with a model you configured in Rainy, and writes the result as one JSON line on stdout, with progress on stderr. A call can be read-only or change files and run commands in its working folder; with a JSON schema the model answers in that shape; steps, tokens, spending and minutes are limited. autosci's `rainy` backend calls models this way; the protocol is in [autosci/docs/rainy-integration.md](autosci/docs/rainy-integration.md).
- **Updates do not cut a research call short**: while a `--rainy-run` call runs, **Restart and install** asks you to let the research pipeline's current step end first.

## 5.0.12 · 2026-12-08

- **Paste a full endpoint as the base URL**: many apps take the whole address, such as `https://…/v1/chat/completions`, while Rainy took `https://…/v1` and appended the path itself, so a pasted endpoint became `…/chat/completions/responses` and relays answered "prompt is empty" or 404. Both forms work now: Rainy drops the path from a full endpoint and picks the API protocol it names, and profiles saved that way are fixed when Rainy starts.
- **The model check suggests the right protocol**: when OpenAI Responses fails on a service that takes only Chat Completions (most relays and self-hosted servers), the check tries Chat Completions and, if that works, tells you to switch the protocol to openai-completions.
- **"Off" sends no reasoning parameter to services Rainy does not know**: it used to send `reasoning_effort: none`, which makes StepFun's step-5 answer off the point; the field is now left out.
- **Keep thinking and command output folded while they run**: a new switch, **Settings → General → Chat → Open while running**, is on by default as before. Turned off, thinking shows one "Thinking…" line and a running command one line with its description; click to see the details.
- **Fold thinking while it runs**: live thinking used to stay open whatever you clicked. Now thinking and a running command's output can be folded or opened at any time, and a card you folded no longer opens again when the command starts printing.

## 5.0.11 · 2026-12-07

- **Use Rainy from other agents**: Rainy works as an MCP server for Claude Code, Codex and Antigravity, without its window open. It offers four tools:
  - `web_search` and `web_fetch`: web search and page reading with your DeepSeek key;
  - `list_models`: the models you configured in Rainy;
  - `subagent`: hands an investigation to one of those models, which reads only the folder the caller names and reports back.
  
  Add it in **Settings → Models → Use from other agents** with one click, or copy the command and run it yourself. Rainy adds itself with each agent's own `mcp add`; for Codex it also raises the tool timeout to 10 minutes.
- **Updates are not blocked by these servers**: setup asks Rainy servers that other agents keep open to exit before it checks that Rainy has closed. After an update, reconnect the Rainy server in the agent once.

## 5.0.10 · 2026-12-06

- **DOMPurify 3.4.18**: the rich Markdown editor and mermaid diagrams filter HTML with this library. 3.4.17 has a moderate advisory (GHSA-qm7q-q8h9-jg8q): with the `SAFE_FOR_TEMPLATES` option on, template expressions could reassemble when sanitized output is parsed again. Neither library turns that option on, so earlier versions were not affected; this update follows the fixed version.

## 5.0.9 · 2026-12-06

- **Strata local models are removed**: Rainy no longer downloads, starts or connects Strata; the Strata card in Settings → Tools and the pointer to it in Settings → Models are gone. To use a model on your own PC, run a local server with an OpenAI-compatible API yourself (llama.cpp or Ollama, for example) and enter its address and model name in Settings → Models → Custom model → Local model. A model saved through the Strata card stays in the model list and works while a server runs at the same address.
- **The Strata files earlier versions downloaded are not deleted**: the program and its engine are in `%APPDATA%\RainyAgent\tools\strata`, the models in the folder chosen then (by default `Strata-data` on the non-system drive with the most room, or `tools\strata\Strata-data` without such a drive). Delete the two folders by hand when you no longer need them; to have Rainy delete them, remove Strata in Settings → Tools of 5.0.8 before updating.

## 5.0.8 · 2026-12-03

- **The Strata card no longer checks the computer again after Rainy restarts**: the model list and the hardware check lived only in memory, so after every new start of Rainy the Strata card in Settings → Tools showed "Reading the model list and checking this computer" for about half a minute. The result is now kept in Strata's folder (`tools\strata\rainy-catalog.json`) and shows at once after a restart. It is used only while the Strata Terminal, the engine version and the model folder are unchanged; once it is a day old it is read again quietly in the background while the last result stays on screen, with no spinner. Downloading or removing a model reads the list again, and removing Strata removes the file with it.

## 5.0.7 · 2026-11-30

- **Settings say how Rainy's Antigravity connection fits Antigravity's terms**: the compliance note under Antigravity in Settings → Models is rewritten. Rainy connects through the ACP interface of the official agy CLI (`agy acp`), a use that section 6 of the Antigravity Additional Terms of Service expressly permits; agy handles sign-in itself, and Rainy never reads its credentials or uses it as a model for Rainy's own agent; conversations run as Antigravity runs them, without Rainy's system prompts or built-in tools; your own Antigravity account and terms apply. An "Antigravity terms" button under the note opens the official terms. The README's feature list and FAQ now say the same. The connection itself is unchanged.

## 5.0.6 · 2026-11-29

- **Regular-expression replace in the IDE changes only what the search shows**: with a regular expression, "Search in files" finds matches with one engine and replaces them with another, fancy-regex. The old fancy-regex let a case-insensitive flag set inside a group carry on past the group (for example `(a(?i)b)c`), so "Replace all" could change text the search results did not list. With fancy-regex 0.20 instead of 0.16 the two agree, and a few rarer constructs no longer match wrongly, such as the conditional `(?(1)(?:b|c))`, which was parsed as something else.
- **A replace with a too complex expression no longer ends the execution backend**: when an expression ran past its backtracking limit in a file, the execution backend used to exit, and Rainy had to be restarted. Now that file is listed as not replaced, with the reason, and the other files are replaced as usual.
- **Lookbehinds of any length**: an expression such as `(?<=price:\s*)\d+` used to be rejected as invalid; it now works, as in JavaScript.
- **Dependency updates**, following Dependabot: Milkdown, the IDE's rich Markdown editor, moves to 7.23, and @vitejs/plugin-react, which builds the IDE's web viewers, to 5, so those viewers (rich Markdown, image, hex, PDF, spreadsheet, Word) are rebuilt; each was opened side by side with 5.0.5 and behaves the same. TypeScript 7 and Vitest 5 are used only in development.

## 5.0.5 · 2026-11-28

- **Much faster message search with many chats**: typing two or more characters in the chat list's search box also searches the chats' messages. The execution backend used to remember the text of only 512 chats, so with more chats every search read the rest of the chat files again from the start, and it held every chat's text in memory while it searched. It now keeps the text within a memory limit (48 MB), newest chats first and one copy of each text, and one listing of the chat folder tells which files changed. In a test with 3000 chats all of it fits, and every search after the first takes under 40 ms of the execution backend's CPU time (it used to take several hundred milliseconds to over a second). Five minutes after the last search that memory is given back.
- **Steadier regular-expression search and replace in the IDE**: the fancy-regex engine goes from 0.14 to 0.16 and brings upstream fixes for a hang when the backtracking limit is hit, and for errors on case-insensitive backreferences over Chinese and other non-ASCII text and on references to a missing group; each of these could make the execution backend hang or exit.
- **Dependency updates**: the Rust dependencies are updated to the versions Dependabot suggested (base64, uuid, ignore, notify). The 13 vulnerability alerts GitHub reported are all in front-end development tools (happy-dom, undici, katex) that are not in the installer and do not affect Rainy; they are updated too, and front-end dependencies no longer take a release younger than two weeks.

## 5.0.4 · 2026-11-28

- **Thousands of chats no longer slow the lists down**: the chat list in IDE mode, the archived chats' window and the "Manage projects" window now draw only the rows in view. With thousands of chats these three used to draw every chat on every redraw: moving the pointer over the IDE chat list took a noticeable share of the CPU, and opening the archived chats' window took hundreds of MB of memory that closing it did not give back. Choosing chats, Shift ranges, Select all and search work as before.
- **Large sidebar groups open in steps**: a group of more than 8 chats ends with "Show 200 more of N", which lists 200 more each time, and "Show fewer" goes back to 8; "Select all chats" in a project's menu opens one step. A title search lists at most 200 chats and says when more match, so you can type more to narrow it.
- **A crash leaves a crash report**: when Rainy has to close after an error it leaves a crash report (where it failed, with the stack) and a memory dump in the `crashes` folder of the user data folder, and the error box names the report. The next start says so once, with a button that exports diagnostics. The diagnostics zip includes the newest reports and dumps; reports are scrubbed of tokens, passwords and the user name like the logs, and nothing is uploaded. When the execution backend fails (in WSL and over SSH too) the same report goes into `host.log`.
- **Singular and plural in English**: counts of one read "Read 1 file" or "1 file goes back…", no longer "1 files".
- **Security fix**: the url component is updated to 2.5.9 (RUSTSEC-2026-0592). Older versions recursed without end on nested `blob:` URLs, which a malicious MCP server could use to make the execution backend overflow its stack and exit. The yanked async-executor 1.14.0 is replaced too.
- **Stricter release checks**: the code has no clippy warnings and any new warning fails the CI build; the dependencies are checked every week for known vulnerabilities, yanked versions, licenses and sources; and a new layout regression test fails if the sidebar groups that 5.0.3 fixed are ever squeezed again.

## 5.0.3 · 2026-11-27

- **Choose several chats and pin, archive or delete them at once**: Ctrl-click chats in the sidebar (Agent mode) or the chat list (IDE mode) to choose them, Shift-click to choose every chat between two clicks, or pick "Select" in a chat's right-click menu. The top of the list then becomes a bar with the count, Select all, Pin (Unpin when all are pinned), Archive (Unarchive when all are archived) and Delete. While chats are chosen a click chooses or unchooses a chat and the right-click menu acts on all of them; Esc clears the choice and Delete deletes it. Deleting asks once and names the first few chats.
- **"Select all chats" in a project's menu**: chooses every chat of the project (unfolding it and listing all of them, even past 8) to archive, delete or pin together. "Archive all chats" now goes in one request and says how many it archived.
- **Search and act on many archived chats**: the archived chats' window has a search field, Select all and a checkbox per row; chosen chats can be unarchived or deleted together. Opening, unarchiving or deleting one chat works as before.
- **New "Manage projects" window**: opened from beside the "Projects" heading in the sidebar or from the project menu in the title bar. Search project names or paths, see each project's path and chat count (with how many are archived), pin, rename or remove one directly, or choose several to pin, unpin, archive all their chats or remove from the list (they are only no longer listed: their chats stay and no files are deleted).
- **The sidebar no longer squeezes its groups when it holds many chats**: since 5.0.0, once the chats filled more than the sidebar's height, the pinned, project and "Chats" groups were squeezed together, each showing only a few rows, and the list did not scroll. Every group is now shown whole and the list scrolls.

## 5.0.2 · 2026-11-27

- **Choose the model and reasoning level of Antigravity and Codex before the first chat**: the model menu used to list an external agent's models only after one chat with it; until then it showed just "Default model" and "This model has no reasoning effort to set." Rainy now reads the list as soon as it finds Antigravity or Codex (`agy models` for Antigravity, Codex's own model query for Codex; neither opens a conversation), so the menu lists each model with the reasoning levels it offers. Re-probe in Settings uses `agy models` too and no longer leaves an empty conversation in Antigravity's history.
- **Settings highlights line up again**: since 5.0.1 the sliding highlight of the segmented buttons in Settings (language, sending while busy, work steps, …) sat about 8 px right of the chosen option, leaving its label at the left edge and a gap on the right; the navigation bar sat low and the Agent / IDE switch's highlight was slightly off. They line up with their options again.

## 5.0.1 · 2026-11-27

- **Now open source under GPL-3.0-only**: from this version on, Rainy's own code and documentation are licensed under the GNU GPL version 3, so you may use, study, modify and redistribute them for personal, academic or commercial work. A modified version you distribute must also be GPL-3.0-only with its complete source, keep the copyright and origin notices, say what was changed, and use its own name, icon and artwork: the Rainy name, icon and pixel pet are not licensed with the code. See NOTICE and TRADEMARKS.md. Settings → General → About has a new License row with the copyright, the license and the warranty disclaimer.
- **The pixel pet in chats too**: with the Optical look on and a wide enough window, a smaller pixel pet stands at the right of the message box in a chat. She looks up while the model thinks and answers and a music note pops up when the reply is done; she stops to watch while you type; pat her three times quickly and she hops twice. When nothing is happening she keeps still and takes no CPU.
- **Finer motion**: collapsible blocks such as tool steps fade in as they open; in Settings the highlight of the navigation and of segmented buttons slides to the new choice; every loading spinner runs at 30 frames a second. With Windows' animation effects off, all of this stays still.
- **Fixes and hardening**:
  - After clicking a switch in Settings and closing it, text in the chat behind no longer keeps a selection highlight.
  - Word documents converted for preview with Word or WPS always open with macros disabled, and Word and Markdown previews drop any scripts in the file.
  - The agent's web preview tool opens only addresses on this computer, and URLs disguised with a backslash can no longer get around that.
  - Paths denied in the Security settings are now skipped by the search tools as well.
  - Overlapping patches from a model no longer crash the Host; the model is told about the error instead.
  - The WSL and SSH runtime downloads only from HTTPS addresses, with every piece capped to its size; the installer handles symbolic links and failed rollbacks more safely.
  - Several reliability fixes in update downloads, Strata, SSH connections and external agents.
- **Lighter**: document previews load their parts on demand, so about two thirds less script loads when a preview opens; encryption now uses a single library, leaving fewer dependencies in the installer.

## 5.0.0 · 2026-11-26

- **A new Optical look**: turn it on under Settings → Appearance → Effects; it is off by default; everything below comes with it, and with it off Rainy looks exactly as 4.13 did. With it on, a new chat is filled with faint characters drifting slowly, brighter near the pointer and rippling where you click; a blue, violet and pink glow comes from behind the message box; cards and the message box turn to glass, and the pickers for where the chat runs, the model and permissions move inside the message box.
- **A usage overview**: a new chat greets you by your Windows user name ("What's next, …?") above an overview card: chats, messages, total tokens, active days, the cache hit rate, the most used model, a map of your days with messages (up to a year; pointing at a day shows its message count), and a comparison such as "These tokens are about 25 copies of Dream of the Red Chamber". The Models tab shows each model's share, the Limits tab what is left of Codex's and Antigravity's usage limits; the overview can show one project, and the last 30 or 7 days. Everything is counted by Rainy from the chats on this computer.
- **A pixel pet**: a small white-haired cat girl stands on the message box. She blinks, twitches an ear and looks at the pointer, now and then strolls a few steps along the box and back; point at her and she hops, with a heart; while the page is still, she sleeps.
- **Reasoning levels in color, and a slider**: in the model button under the message box and in the model list, each reasoning level has its own color (teal and blue for the low ones through violet and pink for the high ones); the model menu sets the level with a slider: click or drag, and it applies when you let go.
- **No extra power drawn**: the animation runs at 10 frames a second, only while the window is in front, a new chat is shown and within 45 seconds of switching to the window, opening a new chat or moving the pointer over the page. In the background, after a while without input, or with Windows' animation effects off, nothing moves and it takes no extra CPU. The glow and the glass are fitted to every color scheme so text keeps its contrast: at least 7:1 for body text and 4.5:1 for secondary text.

## 4.13.0 · 2026-11-26

- **See what a sub-agent is doing**: while a sub-agent (the task tool) works, its card opens and lists each step: the file it read, what it searched for, the page it opened. The step in progress has a spinner, a failed one a red dot, and below them is what it is writing. When it is done the card folds, with the number of steps beside its title; opened, it shows each step and the report it handed back, laid out as Markdown. A sub-agent that ran out of steps, time or token budget is marked "Hit a limit", with a note that its report may be incomplete.
- **A new Prompts page in Settings**: one page explains what the built-in prompt, the global prompt, instruction files (AGENTS.md) and project memory are each for, where they live, when they apply and which comes first. The built-in prompt comes in three model groups (Claude and others, GPT and Codex, Gemini); each can be read, changed and restored to the default. The global prompt has moved here from the Models page. This Host's own AGENTS.md and the current project's AGENTS.md, CLAUDE.md and their .local versions can be read and edited right there, or opened in the editor.
- **Shift+Enter only breaks the line, and a message shows as typed**: in the message box, Shift+Enter inserts a line break and no longer sends the message. A sent message shows in the chat as it was typed: line breaks, indents and blank lines stay, and text such as `Vec<String>`, `<div>` or `2*3*4` is no longer read as formatting (its lines ran together, `<String>` vanished and asterisks turned text italic); web addresses stay clickable.
- **Copy a code block in one click**: each code block in a reply shows its language and a copy button in its corner; after copying, the icon turns into a check for a moment. The copy button under a reply does the same.
- **Compacting says so**: while the earlier conversation is compacted, automatically or on request, the chat shows "Compacting the earlier conversation…" instead of sitting still as if stuck.
- **Codex's and Antigravity's usage limits in view**: the model card and Settings → Models show how much of the account is left and when it starts over. Codex has a five-hour and a weekly window; Antigravity has both for each model group (Gemini models, Claude and GPT models), and the card shows the group of the model in use. Below 20% the model button under the composer says what is left. The limits are read again when the card opens, when a chat with the agent is shown and after each turn; reading them opens no conversation and uses nothing up.
- **The reasoning card is a list**: the lightning mark, the large colored title and the gradient slider are gone. The levels are listed like the models, one row each with a few words on what it trades ("Balances speed and quality", "Thinks deeply; slower, uses more"), the default marked and the current one checked.
- **No blank start**: after a message is sent and before the agent says anything, the chat shows "Waiting for Codex…", with the time once it is past two seconds; also while the model works out its next step between tool steps.
- **Why an agent was not found**: Settings says how many PATH directories and which usual install places were searched, and the error when the file is there but cannot be read. Rainy also looks in agy's own folder (`%LOCALAPPDATA%\agy\bin`) and in the PATH the registry holds now, so after installing a CLI, Re-probe finds it without restarting Rainy.
- **Security fixes**: every tool call of a sub-agent is checked against its chat's permissions, so it can no longer read files outside the project; an SSH Host can no longer open or drive the preview window on this computer; answers to SSH password prompts are kept per server, so one server's password is never sent to another; file and diagnostics tools given both path arguments have both checked; a damaged security setting loses only that entry, the other deny rules stay; a Strata version can no longer point outside its install folder; a launch link with a tab or line break in it is not followed, so it cannot lead to another site.
- **Stability fixes**: with `GIT_CONFIG_KEY_<n>` variables set, git status, diffs and worktrees work again; tool calls without an id or with a repeated one (some OpenAI-compatible services) no longer share undo snapshots; a worktree hand-off no longer loses changes in repositories set to noprefix, an external diff or textconv. Also fixed: the Host crashing on a Node debug launch, reading a large file without line breaks filling memory, downloads and MCP error answers without a length limit, SSH command timeouts not taking effect, output with many control characters being dropped whole, and a deleted chat being written back.
- **Dependencies**: the patch releases with security fixes, tokio 1.54.1, rustix 1.1.6, vite 6.4.6 and vitest 4.1.12.

## 4.12.1 · 2026-11-24

- **Antigravity fitted to the real agy**: checked against agy 1.5.16, a few things it really does differently are fixed. The thinking level now takes effect (the setting sent before was one agy refuses, so it always ran at its default, high). The model list shows the models themselves (Gemini 4 Neon, Claude Opus 5.5 and so on), each with only the levels it offers (Claude has no X-high, GPT-OSS none), instead of one entry per model and level. Usage is what agy reports for each turn; before, how full the context was counted as input on every tool step, so a turn's input could show several times too high and its output as 0.
- **An external agent's steps read clearly**: a command row shows the command it runs (already while it waits for approval) and its exit code; a file row shows the file and how many lines changed, and opens to the change; one file is no longer listed several times because the agent spelled its path differently. The changes bar no longer shows a misleading "+0 −0" when there is no earlier text to compare against.
- **Swarm members are named**: in an Antigravity swarm, a member's commands, changes and approvals say which member it is, e.g. "runner · This command needs your approval". agy gives a member's approval 60 seconds; after that the step fails and the approval bar goes away instead of leaving a button that no longer does anything.
- **External agents' models survive a restart**: the models an agent offers are kept from its probe or chats, so after a restart the composer offers them and their thinking levels without probing again in Settings.

## 4.12.0 · 2026-11-23

- **External agents**: turn on Codex (`codex app-server`), Antigravity (`agy acp`) or any ACP agent in Settings → Models. They have their own section in the model picker, apart from the models you configured, and the two do not affect each other. An external agent uses its own sign-in, models and tools; the chat shows its thinking and tool calls as usual, commands and file changes that need approval show the approval bar, and changes are reviewed in the changes bar (they cannot be undone with one click). Switch the model and reasoning effort beside the composer; after a restart the chat continues the same session.
- **Teams of external agents**: Antigravity's swarm (`/swarm`), teamwork (`/teamwork`) and other subagents, and Codex's sub-agents, show in the Swarm panel: the board with who wrote to whom, the member tree (state, model, what each is doing, checklist progress, and its latest steps when opened) and the swarm's plan. The panel opens when a team appears while the chat runs. Each Codex sub-agent is a card in the chat with its progress and answer, and an approval a sub-agent asks for names it.
- **External agents' slash commands**: in an external chat the `/` menu lists the agent's own commands (such as Antigravity's `/swarm` and `/teamwork`), which go to the agent as typed. Rainy's own `/swarm` is for the models you configured.
- **Background experiments**: a new Experiments tab in the terminal panel starts long jobs on the SSH server (or WSL, or this PC) that run apart from the session, so a dropped connection or closing Rainy does not stop them; set `CUDA_VISIBLE_DEVICES` and the log location, follow the log live, stop or kill.
- **Port forwarding**: with an SSH connection, Ports in the status bar (at the bottom of the sidebar in Agent mode) forwards services on the server (TensorBoard, Jupyter and so on) to this PC, lists the ports listening on the server, and opens a forwarded one in one click.
- **Remote resources**: with an SSH or WSL connection the status bar shows free GPUs, CPU cores (with the cgroup limit) and load; open it for memory, each GPU's memory and processes, and free disk space.
- **Research settings per host**: Settings → Runtime sets, for each SSH host, the Rainy data folder (kept across container restarts), the default working folder, bookmarked folders, preset environment variables, keep-alive, port forwards (optionally started on connect) and notes about the host that the agent is told (which GPU is often busy, say).
- **Upload and download files**: the file tree uploads files from this PC into a project folder (up to 512 MB each) and downloads a file to this PC.
- **Steadier SSH**: the host list reads configs that `~/.ssh/config` pulls in with `Include`; a dropped connection reconnects by itself (up to 3 tries, or retry now); the command palette switches the execution target directly; after an upgrade, the first connection from a PC that used SSH before no longer fails its check (and every retry) because the previous version's Linux application layer was still on this PC.

## 4.11.5 · 2026-11-23

- **Settings → Security**: a new page that manages per-project Allow and Deny rules (commands, paths and tools, with `*` and `**` wildcards; Deny wins) and trusted workspaces. Only trusted workspaces run the repository's lifecycle hooks (`.rainy/hooks.json`, which can block a tool call before it runs and run commands after a call or when a chat ends); `AGENTS.md` and project skills load in every workspace as before.
- **Ask mode asks in two more cases**: reading a file outside the project and running a command in a folder outside it now show the approval bar first. The preview browser only opens the project's server on this machine (localhost, 127.0.0.1); use web fetch for other addresses.
- **Review changes hunk by hunk**: the diff view accepts or reverts single change hunks and has a side-by-side view.
- **Context breakdown**: clicking the context meter beside the composer shows how much the system prompt, project instructions, MCP tools, built-in tools, history and recall index take.
- **Send terminal output to the chat**: the terminal can send the selection or its latest output to the current chat.
- **The agent sees diagnostics**: new read-only tools `lsp_diagnostics`, `symbol_outline` and `module_deps`; after editing a file the agent is told about new errors.
- **SSH reconnects in place**: when the remote backend stopped with the connection, Reconnect restores it in the same window without restarting the app. GBK-encoded Chinese output in the terminal is no longer garbled.
- **Lighter previews**: at most 4 Markdown, PDF, Word and Excel preview pages stay open; an older one reopens when you return to it. Excel files are parsed off the main thread.
- **Safer worktree hand-off**: when the project has changes of its own, handing off a Git worktree chat or an isolated swarm member tries a three-way merge and changes nothing if that fails. New worktrees still bring the project's uncommitted changes, and a hand-off moves only what the chat changed.
- **Limits for swarms and sub-agents**: a swarm stops all members after 40 member turns, 20 million tokens or $20, the coordinator reports, and the count starts over with your next message; a single sub-agent ends early after 1.5 million tokens. Cached context is not counted.
- **Damaged key file recovered**: when `Local State`, which protects saved API keys, is damaged or Windows says this account can no longer open its key (for example after an administrator reset the password), Rainy backs it up, creates a new key and asks you to enter the keys again. When Windows data protection only fails for a while, nothing is changed and the next start tries again.
- **Install and update**: while a program still runs from the install folder (including scripts there started through PowerShell or cmd), setup waits for it or fails clearly instead of overwriting files in use; a failed update restores the previous version. Rainy installed for all users no longer installs updates on quit (that needs administrator rights); update it by hand.

## 4.11.4 · 2026-11-22

- **A missing clangd is named**: opening a C/C++ file on a computer without clangd showed only "C language service unavailable", with "Invalid editor language request" on hover. The status bar now says clangd was not found, a click opens Settings → Runtime, and the hover explains how to get it: import the Windows C/C++ component (it includes clangd) on Windows, use Prepare Ubuntu development tools on WSL or a server, or install clangd yourself and add it to PATH. When a language service fails for another reason, the hover shows that reason.
- **Swarm members sit under their coordinator**: in the sidebar, the chats of a swarm's members are no longer mixed with other chats; they are indented under the coordinator's chat in the order they joined, and an arrow on the coordinator's row folds or unfolds them.
- **Swarms in IDE mode**: the swarm panel was only in Agent mode. In IDE mode the left pane now has a Swarm tab while the chat shown belongs to a swarm, with the same board and members; it opens by itself when a chat becomes a swarm. The swarm icon is now a group of people, so it no longer looks like IDE mode's relations icon.
- **No leftover swarm panel after a new chat**: starting a new chat from a swarm chat closes the swarm panel instead of leaving a page that says the chat is not in a swarm.

## 4.11.3 · 2026-11-15

- **Claude Fable 5.2 support**: Fable 5.2 and Mythos 5.2 were treated as Fable 5. Their reasoning levels now follow their own rules (five levels from Low to Max, High by default), a level change mid-chat keeps the cache, costs are estimated at the official prices ($8 input, $40 output, $0.20 cache reads per million tokens), and they no longer get the prompt additions meant only for Fable 5.1.
- **Claude Sonnet 5.5 cache reads** are now priced at $0.10 per million tokens, so its cost estimates are lower.

## 4.11.2 · 2026-11-14

- **The Orchestrator opens**: with only one model configured, the Orchestrator row of the reasoning card led to the model list with nothing to pick. It now opens a page of its own that explains how planning and executing are split; with other models you pick "A plans · B executes" there, and with one model it says a second one is needed and its **Add a model** button opens Settings → Models.
- **A smaller reasoning card**: the card is narrower, the track slimmer and the level name a size smaller.

## 4.11.1 · 2026-11-14

- **Selections wear the accent**: the chat you are looking at in the sidebar, the selected file in the file tree, the current section of Settings, and the selected row of the command palette, Quick Open, the outline, the terminal list and the composer's suggestions are tinted with the accent instead of gray. The editor tab shown has an accent line along its top. The color follows Settings → Appearance → Accent color, in light and dark themes.

## 4.11.0 · 2026-11-14

- **Agent mode's panel moves to the left**: the files, terminal and changes panel opens on the left of the conversation by default, in the same order as IDE mode: file tree, editor, chat. A button on the panel's header moves it to the right, and Rainy remembers the choice.
- **Orchestrator** (new): the model menu has an Orchestrator section. Pick "A plans · B executes" and the current model reads the code, settles what is unclear and writes a plan, then hands it to the other model, which edits files, runs commands and tests. When three tool calls in a row fail, or the executor finds the plan wrong, the turn goes back to the planner, which repairs the plan and hands it on again. Both models share one conversation, so nothing is lost at a handoff. A new chat can be set up before its first message.
- **Swarm** (new): type `/swarm <task>` in the message box and the chat becomes a coordinator. It splits the task among up to 8 named workers, each a chat of its own working in parallel, optionally in its own Git worktree whose changes the coordinator lands in the project. Everyone posts to one board with @name, @coordinator or @all, and a worker's finished turn is reported to the coordinator on its own. The coordinator has no tools that edit files: it splits, checks and reports.
- **Swarm panel**: a swarm chat has an extra title-bar button whose panel shows the Board, every post in order, and the Members, each working, idle, waiting for approval or failed; click one to open its chat. **Stop all** stops the coordinator and every worker. The panel opens by itself when a chat becomes a swarm.

## 4.10.1 · 2026-11-13

- **Fixed Rainy closing a few seconds after it starts**: a chat with a tool call on a file outside the chat's folder whose path has Chinese characters (a chat in `C:\Users\…\Desktop` reading `C:\迅雷下载\…`) closed Rainy when it was shown, and since the chat opened again at the next start, every start ended the same way. Such paths now show as usual.
- The same kind of fault is fixed where a file is matched to its project: a character whose lower case is longer (the Kelvin sign `K`) could close Rainy too.
- **Errors are reported**: an unexpected error after the window is open now shows a message and goes to `rainy.log`, instead of the window just closing. After one within a minute of starting, the next start leaves the last chat closed so it cannot happen again and again.

## 4.10.0 · 2026-11-07

- **Background notifications**: while Rainy is in the background, a chat that finishes or needs your approval sends a Windows notification; clicking it brings Rainy to the front with that chat. With Do Not Disturb on or a full-screen game running, the notification waits in the notification center and clicking it there works too. Turn it off in Settings → General → Background notifications.
- **Faster downloads**: files of 8 MB and more (update installers, optional modules, Strata) are downloaded as six ranges at once; a cancelled download resumes every range where it stopped, and a server without ranges gets one connection as before. This helps most where a single connection is throttled (proxies, cross-border links).
- **Faster message search**: after the first search, only what was added to each chat is read, instead of every chat file again.
- **Worktrees bring `.env`**: put a `.worktreeinclude` (written like `.gitignore`) at the project's top, and a new worktree gets the files Git ignores that it names, such as `.env`.
- **Drives attached after WSL started**: Windows drives connected after WSL started (external disks, `subst` drives) are now mounted and offered in the folder browser.
- **Quitting without a pause**: quitting hides the windows first and stops the Host off the interface thread; an opened thinking block stays open when the reply is saved.

## 4.9.1 · 2026-11-07

- **No more "How do you want to open this file?" for .bat and .cmd**: 4.8.1 took back Rainy's registration for batch files, but Windows also keeps a record of the handlers it has seen appear for a type, which outlives them, so the prompt could still list Rainy. Rainy now removes its entries for `.bat`, `.cmd`, `.sh` and the other scripts from that record when it starts; Windows' own entries stay.

## 4.9.0 · 2026-11-07

Chats and projects are organized the way the Codex app does it.

- **A sidebar by project**: only New chat and Search stay on top; the global project picker is gone. Below come the pinned chats, every project (also one without chats) and the chats outside any project. A project is one row that folds or unfolds its chats; under the pointer it offers a new chat in that project and its menu: rename, pin, add folder, archive all chats, remove from the list. Pinned projects come first and the rest follow their latest chat, so choosing a chat never moves them.
- **New replies at a glance**: each chat shows how long ago it was active (now, 5m, 3h, 2d). A chat that finished replying while you looked at another one gets a dot and a bold title until you open it.
- **Search inside chats**: besides titles and folders, search looks through your messages and the replies, with the matching line under each chat.
- **Archived chats on their own**: "Archived" at the bottom of the sidebar opens a window to open, restore or delete them, instead of swapping the whole list.
- **Worktrees**: a new chat in a Git project can run "In the project (local)" or in its "Own worktree", chosen at the bottom left of the composer. In a worktree the chat works in a separate copy of the project's repository (with your uncommitted changes), away from the files you are editing, and several can run side by side. When it is done, its menu creates a branch from the worktree or hands it off to the project: everything it changed, commits and new files included, comes into the project as uncommitted changes and the chat continues there; changes in the project that conflict leave everything as it was. Deleting the chat deletes its worktree.

## 4.8.1 · 2026-11-06

Two fixes for problems that showed up after updating.

- **.cmd and .bat files run again on a double-click**: with "Offer Rainy for file types" on, earlier versions also offered Rainy for batch files and shell scripts and wrote that again on every start. Windows then asked which app should open them, and once Rainy was the choice, a double-click opened them as text in Rainy instead of running them. Rainy no longer registers `.bat`, `.cmd`, `.sh`, `.bash` or `.zsh`, takes back what earlier versions wrote for them, and when their default app was set to Rainy, gives them back to Windows so they run again. A different app you chose for them stays.
- **Strata no longer downloads models you already have**: without a chosen folder, downloads went to whichever drive had the most free space at that moment, so after one model filled a drive the next look went to an empty folder on another drive and the model seemed gone. The download folder now stays where the models are and is saved with the first download. Model files from earlier downloads in any drive's `Strata-data` are found: finished ones offer "Use the downloaded files", unfinished ones "Continue downloading" with what is left, and neither starts over. Choosing a data folder's `models` folder, or one model's folder, under "Change" now means that data folder.
- **Faster Strata downloads in mainland China**: with a Chinese interface, models come from ModelScope (the same files as Hugging Face) unless you chose a source.
- Setting up model files that are already here no longer shows "0 of 66 GB" as a download.

## 4.8.0 · 2026-11-03

The project map now helps you get started in a project.

- **Project tour**: the AI reads the project's README, notes such as AGENTS.md, build files and the declarations of its central files (with line numbers), and writes how to run it, which files to read first, how its key features flow through the code, and where to make common changes. Every file and line opens in the editor with a click; paths and lines the AI got wrong are dropped, so no link points nowhere. When files were added or removed since, the tour says it may be out of date.
- **File relations**: a new icon in the side pane shows which files the file in the editor imports, which import it, the packages it uses and what the tour says about it; click a file to go there, and the pane follows.
- **AI footprint**: the project map lists, turn by turn, which files the AI read and changed, what it searched for and which commands it ran, read from the chat itself, so turns from before the map was opened are there too.
- The architecture graph and file blocks moved to the Structure tab.
- A narrow side pane shows its tabs as icons, so all of them fit.
- The project map follows the chat selected now (it used to keep the one selected when the map opened).

## 4.7.2 · 2026-11-03

A slimmer installer: from 27 MB to about 16 MB.

- **The Linux part downloads when used**: the Linux build WSL and SSH use (about 10 MB) is no longer in the installer; it downloads once, the first time a version starts on WSL or connects to an SSH server. People who use only Windows never download it.
- **The native interface is 1.5 MB smaller**: `RainyAgent.exe` is built with full link-time optimisation, with the same features and speed.
- **The viewer pages are 1.7 MB smaller**: Mermaid diagrams in Markdown no longer bring the ELK layout engine (a diagram asking for ELK uses the default layout), and a license text that several packages share is printed once.

## 4.7.1 · 2026-11-03

More good-looking fonts, and a slimmer message box.

- **Eight open-source fonts**: Settings → Appearance has an interface font and a code font. Besides Windows' Segoe UI, Microsoft YaHei, DengXian, Consolas and Cascadia Code, choose Inter, Geist, Noto Sans SC and LXGW WenKai, and for code JetBrains Mono, Fira Code, Geist Mono and LXGW WenKai Mono. They download when chosen (0.2–26 MB, checked, applied at once), so the installer stays the same size.
- **The message box is one slim bar**: as in Claude, the plus, the text and the send button share one centred line, and the bar grows as you write more. The model, its reasoning and the permission mode sit under its right end.
- Tool lines show files in the project by their relative path, also when the model passed a full one; the English changes bar no longer says "1 files".

## 4.7 · 2026-11-02

Long Claude chats start answering sooner; every model reads back by default; tool calls no longer stand out in the chat.

- **Claude sends only what is new**: on Anthropic's own API, chats and sub-agents use Anthropic's new message threads: the first request sends the whole conversation, and each later step uploads only what was added since the previous reply, which the server continues from. Measured on Haiku 5.5 with the context growing from 10K to 140K tokens, the wait for each step's first output fell from 4.2 s to 2.4 s on average and a whole turn from 54–70 s to 33 s, at the same cost. When the chat is compacted, cleared or edited, the model or reasoning effort changes, or more than five minutes pass, Rainy sends the whole conversation again by itself; where Anthropic refuses a thread, requests go out whole as before. Relays and other providers are unaffected.
- **Read back by default**: when the context fills up, every model now leaves an index and reads the record back when needed instead of writing a summary. On DeepSeek V4.1 Flash it kept every detail too and cost about 29% less on the turns that compacted ([comparison](docs/context-retrieval-research.zh.md)). Settings → General → When the context fills up offers Read back and Summary; a saved Auto reads back.
- **Tool calls as one quiet line**: commands, file reads and history lookups are no longer bordered cards but a line of muted text like "Thought", part of the background; a spinner shows while one runs, a dot when it failed or waits for approval, and a click opens the details.

## 4.6 · 2026-11-01

Long chats no longer lose details to summaries, and chats with screenshots or Chinese text stop compacting far too early.

- **Context counted right**: a screenshot was counted as its base64 text, so chats with screenshots were compacted when they used a tenth of the window (in real chats, 60k-270k tokens were counted as 720k-760k). Images are now priced by their size, Chinese text at a token and a half a character, and within a task Rainy starts from the token count the provider reported.
- **Old tool outputs leave the context first**: when the context fills up, the oldest command outputs and file reads are cleared, leaving a one-line note in their place, before anything is summarized.
- **Nothing is lost**: the agent's new `recall` tool reads any earlier message, command output or pasted document back word for word, so an exact error line, path or rule survives however long the chat gets.
- **When the context fills up** (Settings → General): Read back leaves an index of the earlier conversation instead of asking the model for a summary, with no extra request; Summary keeps the old way. Auto uses Read back for Claude, which in Rainy's tests on Haiku and Sonnet 5.5 kept every detail and cost 25-30 % less and took 27-45 % less time, and Summary for other models. [The comparison](docs/context-retrieval-research.zh.md).

## 4.5 · 2026-10-29

The agent works with each model the way the model's own vendor tunes it, so GPT, Claude, Gemini and Chinese models get close to their results at home.

- **Per-model adaptation**: Rainy recognizes the model family and gives it the guidance, edit tool and plan tool of the agent its vendor tunes it with. Claude follows Anthropic's prompting guidance for each model (Fable 5.1 also gets the nudge Anthropic recommends to batch independent tool calls); GPT-5 and later work like in Codex; Gemini follows Gemini CLI's rules; DeepSeek, Kimi, GLM, Qwen and MiniMax, which their vendors tune for Claude Code, get Claude Code's tools. Nothing to configure; switching models mid-chat switches too. [Details and sources](docs/model-adaptation.md).
- **`apply_patch` for GPT**: GPT models change files with Codex's patch format, several files in one call, on OpenAI's own API as the grammar-checked freeform tool Codex uses. A patch that does not fit changes nothing; files keep their encoding (GBK included) and line ends; the card shows a diff per file, and each file, a deleted or moved one too, can be undone.
- **The model's plan as a checklist**: models keep their task list with their own agent's tool (`todo_write`, `update_plan` or `write_todos`), and the chat shows it as a checklist with the progress in its title.
- **Automatic updates, on by default**: Rainy still checks for a new version shortly after it starts and every six hours, downloads it in the background and offers to restart; when you choose Later or just keep working, the update now installs silently as you close Rainy, so the next start is the new version. Settings → General → Automatic updates turns this off.
- **Strata uses what you already have**: a Strata you installed yourself is found and used as it is, with its engine and models (Rainy neither updates nor removes it). Under **Models you have**, choose a model file or folder (from an earlier Rainy, Strata's own app or GGUF files downloaded by hand): Strata recognizes the model and uses the files where they are instead of downloading them again. The files an earlier Rainy left get **Use these models**, and their note no longer calls them unused.
- A tool called with the wrong letter case still runs, and an unknown tool is answered with the list of tools. The changes bar no longer misses edits to GBK files. Closing the window no longer crashes Rainy on the way out, which left the Host and Strata to be stopped by Windows. Compaction summaries keep the approaches tried and the exact details.

## 4.4 · 2026-10-29

A new Agent mode puts the conversation in the middle of the window, and reasoning effort follows each model's official levels.

- **Agent mode**: Rainy opens on a conversation-first layout with the chat in the middle, the chats on the left grouped by project with pins and folding, and the files, terminals and the chat's changes on the right when you want them. The buttons at the left of the title bar or **Ctrl+Shift+A** switch back to IDE mode at any time, keeping the chat, its draft, running work, open files and terminals; the choice is remembered on this PC. **Ctrl+N** starts a new chat and **Ctrl+B** shows or hides the sidebar.
- **Official reasoning levels**: each model shows only the levels its provider documents, and GPT, Claude, DeepSeek, Qwen, GLM, Kimi, Gemini, Grok and others get their own request parameters, starting at the provider's default. Models that always reason or cannot reason say so. Older versions still read the settings and chats this one saves.
- **A model and reasoning card**: the button under the composer shows the model and its effort and opens a GPT-style card with the level in large type, a slider (drag it or click a level's name) and a reset to the provider's default; the model's name switches models.
- A chat created for a message is no longer selected after you moved to another one meanwhile; restoring the last archived chat leaves the archived view.

## 4.3 · 2026-10-29

Third-party tools become downloads: Strata local models follow Strata's newest release with a recommendation for this PC, and Tab completion is fixed.

- **A new Settings → Tools page**: Rainy ships no third-party tools; download what you need and uninstall it any time. The editor's Python tools (Ruff, ty, debugpy, about 26 MB) and JavaScript / TypeScript tools (TypeScript 7, js-debug, about 11 MB) are downloaded here too; without them the status bar says which download a language needs and opens the page. The installer is smaller for it.
- **Strata follows its newest release**: Rainy downloads Strata's latest version (checked against its install manifest, GitHub's digest and Strata's signed feed) and the engine for this PC's graphics card, then updates it when no model runs. The Strata 0.1.39 runtime Rainy used to provide is gone; the old component can be deleted in one click.
- **A model table with one-click downloads**: every model and size Strata supports, each with its download size, the memory it needs and whether it fits, fits slowly or does not fit, plus the size Strata recommends for this PC. Downloads show progress, can be cancelled and resumed, come from Hugging Face or ModelScope, and go to the roomiest non-system drive by default. Then Start, and Connect and set as default to chat.
- **The "tmp" error is fixed**: every Strata process gets Rainy's own folders and a writable temporary folder with an ASCII path, so it starts under a Chinese user name or an unusable TEMP, and it all ends with Rainy.
- **Tab completion**: AI suggestions no longer repeat the indentation, word or closing bracket already around the cursor; Tab with the completion list open takes the highlighted item (it used to insert spaces); an auto-import completion adds its `import` line and no longer repeats the letters typed; Enter after a wrapped long line keeps its indentation. In the chat box Tab only completes a `/command` and Enter runs it, and typing `@file` quickly no longer picks an outdated result.
- **Steadier**: Ctrl+K V and the changed-on-disk banner work in Markdown pages; Ctrl+F finds text in PDFs; the hex view can read a file as text in GB18030, UTF-8 and other encodings; closing the window and updating no longer freeze the interface; SSH hosts whose config sets a `RemoteCommand` (such as attaching tmux) work; a WSL Host that ignores stop is ended completely; more errors follow the interface language.

## 4.2 · 2026-10-25

A full checkup: Markdown no longer damages files, the image, PDF and hex views are back, and many details are smoother.

- **4.2.2: a reasoning slider, an image input switch per model, and pasted screenshots that work.** A strength meter beside the model name opens a slider with off, low, high and max; the level applies when you let go, and the model menu lists only models. Thinking blocks show Rainy's mark, which breathes while the model thinks. **Settings → Models** turns image input on or off for each model, and the DeepSeek preset takes images (models you saved keep their setting). A screenshot pasted on Windows showed a blank thumbnail and reached the model with the wrong type; images are now typed by their content and screenshots sent as PNG. Unused interface strings and 13 MB of retired tool catalog files are gone.
- **4.2.1: Markdown saves what you wrote.** On lines edited in the rich view `$5` is no longer saved as `\$5`, and reference links such as `[text][1]` keep their form and definitions instead of becoming inline links. Typora's `[TOC]` (updated as headings change, clickable, also in previews and exports) and `==highlight==` (toolbar button or Ctrl+Shift+H) work. Ctrl+Shift+V toggles the preview also while the rich view or the preview has the keyboard.
- **Markdown no longer damages files**: the first rich edit of a file with Windows line ends (CRLF) appended a second copy of the document, and editing a list item next to blank lines could drop or repeat other items. Saving now changes only the lines you edited and keeps the line ends. When the AI changes an open file the page shows the new text at once, your next edit no longer overwrites it, and Ctrl+Z undoes only your own typing.
- **Markdown closer to Typora**: code blocks in the light mode follow the color scheme instead of a dark theme's gray text; table borders, selected cells and the / menu's current item are visible. Enter in a table goes to the next row, Ctrl+Enter adds one. A ` ```latex ` block stays code and amounts such as `$5 to $10` are no formula. The / menu inserts images (Ctrl+Shift+I). Previews and exports leave out HTML comments (`<!-- notes -->` used to be printed into PDFs), show `<img style="zoom:50%">`, `<br>` and sub/superscripts, link footnotes and draw Mermaid diagrams. The split view scrolls both sides together; Ctrl+Shift+V toggles the preview, Ctrl+K V the split. The status bar shows the word count, and no meaningless "line 1, column 1" in the rich view or preview.
- **Images, SVG and hex are back**: images zoom, pan, show pixel colors and a checkerboard behind transparency, and can be added to the chat; AVIF, APNG, CUR and more open. SVG shows the picture with source and split views. Binary files open in a hex view with go-to and copy.
- **PDF**: text can be selected and copied and links clicked; zooming or resizing keeps your place; Ctrl+wheel and Ctrl+= / Ctrl+- zoom; protected PDFs ask for the password; Extract text keeps line breaks and adds no spaces between Chinese characters. In the light mode pages sit on a gray backdrop and spreadsheet grids and headers are visible. Narrow toolbars fold into a More menu. Office conversion failures are explained in your language.
- **Chat**: a failed send puts your text and images back; each chat keeps its own draft; long chats load older messages; chat history can be searched, is grouped by project, and archived chats can be reached again. Tool cards show diffs with +/− counts and exit codes, open the file and undo a single change. Enter allows and Esc denies once the approval bar has focus. A new chat can pick its permission mode first.
- **Interface**: notifications are no longer hidden behind PDF, Markdown and other pages; the title bar turns into icons when narrow and always keeps the window buttons; pane sizes are kept per project; the status bar shows the Git branch and change count; warning text and selected buttons are readable in the light mode; Chinese 。 and ， never start a line. Errors on WSL and SSH are in your language, with the original message below.
- **Sturdier**: `grep` no longer fills memory on huge files and searches UTF-16 files; Stop works at once on a stuck HTTP MCP tool; an MCP server writing GBK Chinese on stderr stays connected; the reply limit is no longer tiny right after compaction; a damaged `settings.json` or `desktop.json` keeps what is valid and saves the original aside. The Strata engine exits with Rainy; interrupted component downloads start over; an update without a signature is refused; a window left open checks for updates every six hours. Empty `node` folders left after updating from 4.0 are removed.

## 4.1 · 2026-10-23

No Node.js anywhere, and Strata local inference is back.

- **4.1.1: Markdown editing you can see.** In the rich editor the selection toolbar, the / menu, the + and drag handles beside each block, list numbers, checkboxes and table buttons were all but invisible in the dark mode; in the light mode code blocks, table headers and front matter merged with the page. All of them now stand out in every color scheme, and floating panels have a border and shadow. The block handle no longer sits outside the window, the / menu fits a short pane, tooltips of the toolbar, links and tables are in Chinese, code blocks use Rainy's code font, and diagrams take the page's colors. The preview and split views show front matter in its own box instead of a rule and a large heading. The tab of the open file is scrolled into view after a restart.
- **The backend is a Rust program**: what runs your chats, the agent's tools, files, terminals, runs and debugging is now `rainy-host`, a native program, on Windows, in WSL and on SSH servers. Rainy no longer contains Node.js: the installer shrinks from 67 MB to 52 MB, about 165 MB installed (4.0: about 280 MB). Chats, settings, keys, projects and project memory keep their formats, so 4.1 opens what 3.x and 4.0 wrote and the other way round. The Linux runtime that WSL and SSH servers download shrinks from 53 MB to 27 MB (about 110 MB installed on a server, 250 MB before).
- **Native language services**: ty for Python and TypeScript 7's native compiler for JavaScript and TypeScript (completion, errors, go to definition, references, rename and formatting); Ruff still formats Python. Running and debugging your own JavaScript and TypeScript uses the Node.js installed where the project runs.
- **Strata local inference is back** in **Settings → Models → Strata local model**: download the engine (about 533 MB), choose your Qwen3.8 Flash Next GGUF (or a model folder or Strata profile) and its MTP weights, start it, and connect it as the default model. A Strata server started elsewhere is recognized and never stopped by Rainy. A WSL or SSH project connects only when it can reach the server; Rainy never falls back to a cloud model.
- **MCP tools one by one**: under each server in **Settings → Skills & MCP**, "Tools: x / y enabled" lists the server's tools with a switch each, Enable all and Disable all; hovering a tool shows its description. A switch takes effect at the next message without reconnecting the server.
- The send button stays in view in a narrow chat panel with a long model name.

## 4.0 · 2026-10-22

The interface is now a native program: no Chromium inside, faster to open and lighter to run.

- **Native interface**: the window, chats, editor, terminal and settings are drawn on the GPU with Rust and GPUI; the installer no longer carries Electron and its Chromium and shrinks from 180 MB to 67 MB, about 280 MB installed (3.9: about 570 MB). The backend is unchanged: the Windows, WSL and SSH execution environments, and your chats, settings, keys and projects carry over, so an upgrade from 3.9 needs no setup.
- **Document previews use the WebView2 that comes with Windows**: PDF, Word, Excel, PowerPoint, rich Markdown, the project map and the AI's built-in browser work as before. Windows 11 includes WebView2; on Windows 10 without it, opening such a file says how to install it.
- **Language services in the editor**: Python, JavaScript / TypeScript and C / C++ get completion, hover, error squiggles, go to definition (F12), find all references (Shift+F12), rename symbol (F2) and formatting (Shift+Alt+F), also on the right-click menu.
- **Editor AI**: grey inline suggestions (Tab accepts; turn them on in Settings); select code and press Ctrl+K to say how to change it, the new code goes straight into the editor, Ctrl+Enter keeps it and Esc restores the old; send the selection to the AI; "Fix with AI" on every problem in the list.
- **Run and debug**: the Run button and its menu in the title bar, run configurations (arguments, environment, interpreter, single-file or CMake builds for C/C++); Ctrl+F5 runs, F5 debugs, F9 sets breakpoints, F10 / F11 / Shift+F11 step, Shift+F5 stops. The bottom panel has Terminal, Problems and Debug pages; Debug shows the call stack, threads, breakpoints, variables, watches and a debug console, and the editor marks breakpoints and where execution stopped.
- **The command palette** (F1 or Ctrl+Shift+P) has every 3.x command; the project map, the Markdown outline, PDF / HTML export, focus and typewriter modes and adding folders to a project are all there.
- **Strata local inference is not offered yet**: its engine manager has not moved to the new interface; keep 3.9 if you need it.

## 3.9 · 2026-10-21

Write Markdown the way you do in Typora, and open files straight from Explorer.

- **3.9.2: import MCP servers from JSON.** In **Settings → Skills & MCP**, Import JSON takes the MCP configuration of Claude Desktop, Claude Code, Cursor, VS Code, Windsurf, Cline, Roo, Zed, Gemini CLI, opencode, Continue, Cherry Studio, or a snippet copied from a server's page, pasted or chosen as a file; comments, trailing commas, Markdown fences and single-backslash Windows paths are read. Each server is shown first with its secrets hidden, and only the ones you check are added; servers you already have are left out. MCP JSON pasted into an empty new-server form opens the import. Servers that only speak the older HTTP+SSE transport now connect.
- **3.9.2: folders on mounted disk images open.** A folder on a disk mounted by a forensic tool such as 火眼, a RAM disk or another virtual drive was refused as "not a folder", because Windows could not name its volume; Rainy now resolves such paths itself.
- **3.9.2: the window stays where you drag it.** Dragging the window partly off the screen no longer makes it jump back; it is brought back only when its title bar is out of reach.
- **3.9.2: Explorer integration removes even less.** Turning a part off no longer touches a part Rainy never registered, keeps the RainyAgent.exe entry Windows writes when you pick Rainy under "Choose another app", and leaves the keys above Rainy's own when it does not know whether they were there before. A switch that fails to turn on is saved as off again.
- **3.9.1: Explorer integration is opt-in.** 3.9.0 registered "Open with Rainy" and Rainy's file types by itself, and file types without a default app then opened in Rainy. Both parts are now off until you turn them on in **Settings → General → System integration**; the update removes what 3.9.0 wrote. Turning a part off removes only Rainy's own registry entries, never other apps' or keys you had.
- **Explorer integration** (off until you turn it on, since 3.9.1): right-click a file, a folder or the background of a folder for "Open with Rainy" (on Windows 11 under "Show more options"). Rainy is listed under "Open with" for Markdown, text and common source code files and can be made their default app in Windows' Default apps settings; while Rainy is running, files opened this way go to the same window. A file opens in the project that holds it, or with its folder as the project. Both parts are switched in **Settings → General → System integration** and are removed when Rainy is uninstalled.
- **Outline**: a new side pane lists the document's headings, marks the one you are reading and jumps to any of them.
- **Find and replace**: Ctrl+F / Ctrl+H in the rich view, with match case and replace all; a replacement is undone in one step.
- **Pasted images**: paste a screenshot or drop an image into a document and it is saved to an `assets` folder next to it (or a "name.assets" folder, or the document's own folder, set in Settings) with a relative link. Pasted images used to become broken temporary links.
- **Math and diagrams**: math blocks and Mermaid diagrams show only their rendering until you click them, then their source with a live preview, as in Typora.
- **Front matter** gets its own editable box at the top instead of being rendered as a rule and a heading.
- **Typora's shortcuts**: Ctrl+0–6 for paragraph and headings, Ctrl+= / Ctrl+- to change the heading level, Ctrl+T table, Ctrl+Shift+K code block, Ctrl+Shift+M math block, Ctrl+Shift+Q quote, Ctrl+K link, Ctrl+/ source view; Ctrl+click opens a link (a web address, a project file or a `#heading` in the document).
- **Focus mode (F8) and typewriter mode (F9)**; the status bar shows the word count, with characters and reading time on hover.
- **Export to PDF or HTML** from the File menu or the "…" menu of the editor, with images, math and diagrams embedded, ready to send. PDFs get bookmarks from the headings, and their Chinese text copies and searches as written: characters such as 二 and 文 no longer come out as the look-alike Kangxi radicals that PDFs printed by many Chromium-based apps contain.
- Typography follows Typora's GitHub theme: bold headings, underlined first and second levels, bordered tables and roomier lines.

## 3.8 · 2026-10-19

Lighter: smaller downloads, less CPU while idle and while a reply streams.

- **The WSL / SSH runtime base shrinks from about 277 MB to about 53 MB**: it is packed with xz and leaves out what the Host never reads (Node.js headers, a second copy of Ruff, the debugger's sources and other platforms' binaries). The offline Ubuntu 26.04 development packages (about 165 MB) are downloaded only when you prepare the development tools, and the download is deleted once they are installed. This update downloads the new base once.
- **Less work while idle**: the rain behind empty views draws at most about 60 frames a second (24 while the window is in the background) at a lower canvas resolution, about a third of the idle CPU it used on high-refresh displays; the running spinner turns on the GPU instead of being repainted every frame.
- **Smoother long replies**: while a reply streams, only the turn that grows renders again and only its last Markdown block is parsed again; the Host sends the page only the new text, with the whole reply every 2 seconds, so far less goes over an SSH tunnel.
- **Faster start**: Settings and code highlighting load on first use, cutting the startup script from 1010 KB to 790 KB; math ships WOFF2 fonts only.

## 3.7 · 2026-10-19

The agent keeps servers running, checks its own work and hands searches to sub-agents.

- **Background commands**: a development server or watcher keeps running in the background; the agent gets an ID, goes on working, reads the new output when it needs it and stops the command when done. The commands are listed above the message box with a stop button each and end when the chat closes.
- **It checks its own work**: after changing a web application the agent opens it in a preview window on this machine, reads the page, its console errors and its failed requests, clicks and types, and looks again. The preview opens local addresses only and carries no sign-ins.
- **Sub-agents**: a long search goes to a sub-agent that only reads and answers with one report, so the conversation keeps its room; sub-agents started in one step run at the same time.
- **Faster suggestions**: editor suggestions stream in as they are written, are requested 0.18 s after typing stops, and continue right after Tab accepts one.

## 3.6 · 2026-10-18

Updates no longer set up the environment again, and Rainy is lighter.

- **No Linux runtime download after an update**: every update used to download the Linux runtime (about 280 MB) again on the first WSL or SSH start. It now comes in two layers: a base that rarely changes (Node.js, dependencies, IDE tools) and an application layer of a few MB that ships with the installer. While the base is unchanged, an update swaps in the new application layer without downloading or reinstalling anything; the update from 3.5 to 3.6 reuses the environment you already have, too.
- **Interactive answers removed**: they suit plain conversation better than Rainy's agent work, so they are gone, with the chart and 3D libraries they shipped.

## 3.5 · 2026-10-17

- **Every screen and scaling**: at high display scaling (such as 225%) or on small screens the menus no longer run under the search box; the window fits the screen's work area when it opens, when it moves to another display and when the scaling changes; the chat pane follows the window width until you resize it.

## 3.4 · 2026-10-17

Notes and documents are easier to work on.

- **WYSIWYG Markdown**: a .md file opens formatted, and you type on it as in Typora; headings, lists, task lists, tables, code blocks and LaTeX math take shape as you write, and `/` inserts any of them. Source, Preview and Split are one click away. Saving changes only the lines you edited, so escapes, blank lines and table spelling elsewhere in the file stay as they were.
- **Chinese PDFs no longer come out blank**: PDFs that do not embed their Chinese fonts, as many papers and official documents do not, used to show only their English text; now the Chinese shows too.
- **Password-protected Office files** say that they need their password and offer Open in default app, instead of hanging on a password prompt nobody can see.

## 3.3 · 2026-10-17

The AI can go online: look up current documentation, papers, version numbers and error messages, then read the pages it needs in full.

- **Search the web** with DeepSeek's own search engine: titles, links, dates and summaries, with `site:`, `"exact phrase"`, `lang:zh` and `after:2025` syntax. Links in the result card open in your browser.
- **Read a web page** as Markdown. Reading a site for the first time asks you first, and you can remember the site; fully automatic chats do not ask.
- **DeepSeek only**: it uses the API key of the DeepSeek model you added, and your DeepSeek account pays (5 yuan per 1,000 searches or page reads; failed and empty requests are free). Without a DeepSeek key the two tools do not appear. Turn it off in **Settings → Models → Web search**.

## 3.2 · 2026-10-17

Rainy turns from CTF to office work, research and coding. Open a folder of papers, reports and spreadsheets and click a file to read it, instead of a screen of hex.

![A PowerPoint deck converted by PowerPoint on this PC and shown in Rainy](assets/office.png)

- **Word**: Rainy draws .docx files itself as paginated paper with headings, tables, pictures, headers and footers, no Office needed. For the exact Word layout, click **Office layout**.
- **PowerPoint and legacy Word**: .pptx, .ppt and .doc files are turned into PDF by the Microsoft Office (or WPS) installed on your PC, so charts, tables and fonts match the original and the text can be extracted. Without Office, Rainy lists the text of each slide.
- **Excel**: .xlsx, .xls and .ods files show as tables with fixed row and column headings, merged cells and a tab per sheet.
- **Open in default app**: one click hands a document to Word, PowerPoint, Excel or WPS for editing (documents only; programs are never started).
- **Small files explained**: a `~$` file says it is an Office lock file and who has which document open; a `.lnk` shortcut shows where it points.

## 3.1 · 2026-10-16

Rainy now looks like its name.

![Rain on an empty editor and a new chat, with a ripple where the background was clicked](assets/rain.png)

- **Rain on empty views**: the welcome view, an editor with no file open and a new chat show light, slanted rain in your accent color, with small rings where drops land. Click the background and a ripple spreads, pushing and lighting the rain it passes. It follows the color scheme and accent, pauses while the window is hidden, stays still when Windows asks for reduced motion, and can be turned off in **Settings → Appearance → Motion**.
- **A living mark**: the Rainy mark takes your accent color. Point at it and its three bars fall like rain; in the top bar they keep falling while the current chat works, and finish their fall when it stops.
- **Reasoning as a rain cloud**: the reasoning row shows a rain cloud instead of the atom icon inherited from DeepSeek Harness, and its drops fall while the model thinks.
- **New typefaces (3.1.1)**: Latin text uses the bundled Hanken Grotesk and code, the editor and the terminal use Geist Mono, so Rainy looks the same on every PC; Chinese stays in Microsoft YaHei. Your own choices in **Settings → Appearance → Fonts** still come first.
- A refreshed application icon with a light-to-deep blue tile, and the last DeepSeek Harness names removed from the interface code.

## Earlier releases

3.0 added SSH remote development and dropped the CTF toolkit; 2.5 added project-wide search and replace, the command palette and the Git panel; 2.4 the project map and review of the agent's changes; 2.3 inline AI completion and Ctrl+K edits. See the [release notes](https://github.com/RainyMarks/Rainy/releases) for every version.
