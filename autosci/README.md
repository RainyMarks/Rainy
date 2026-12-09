# autosci: automated research pipeline

English | [中文](README.zh.md)

Give it a research problem and the code of the current best method, and it runs one full round of research:
1. Reproduce the baseline and measure where it fails.
2. Extract the limitations of existing methods, generate ideas and check their novelty.
3. Test ideas on a subset, then on the full benchmark, and evolve ideas from the experiment traces.
4. Run ablations and mechanism (intervention) experiments on the best idea.
5. Write a paper, simulate peer review and run the experiments the reviewers ask for.
6. Meta-review; if it does not pass, go back and revise the method.
7. Finish with an integrity audit.

The pipeline follows Google's ScientistTwo ([arXiv:2609.19644](https://arxiv.org/abs/2609.19644), September 2026). The paper released neither code nor prompts; autosci implements Section 3 and Appendix A.2 of the paper with its own prompts. autosci is an optional component of Rainy; the interface between the two is specified in [docs/rainy-integration.md](docs/rainy-integration.md). The design notes ([docs/设计说明.md](docs/设计说明.md)) compare autosci with the paper. Both documents are in Chinese.

Logs, reports and prompts are currently in Chinese only. The generated paper and code are in English.

## Quick start

Requirements: Python 3.11+ (standard library only), git, and a model backend: Rainy (`--rainy-run`) or the Claude Code CLI (`claude`).

Check that the backend works (`--code` has the model write and run a file in a temporary directory):

```powershell
python -X utf8 -m autosci doctor --backend claude --model sonnet --code
```

Run this in a regular terminal: a process started from a Claude desktop session does not inherit the login or relay settings of your terminal.

With the Rainy backend, `doctor` lists the models configured in Rainy and test-calls the default one; add `--task <task directory>` to check the models, reasoning levels and web access that task needs:

```powershell
python -X utf8 -m autosci doctor --backend rainy
```

Walk through the whole pipeline at no cost (mock backend, toy task, about one minute):

```powershell
python -X utf8 -m unittest discover -s tests -v
```

Run the toy task with real models (classification under label noise, needs numpy only; the budget in `task.toml` is 30 USD, and the run pauses when it is reached):

```powershell
python -X utf8 -m autosci run examples/toy_noisy_labels --run try1
```

```powershell
python -X utf8 -m autosci status examples/toy_noisy_labels/runs/try1
```

For the Rainy backend, add `--backend rainy`. `--model <provider/model>` sets the model of all three roles (text, review, code); agents given their own model in `agent_models` keep it. Without it, model names in the task configuration that are not Rainy model names (such as the defaults sonnet and opus) are replaced by the model selected as default in Rainy, and `run.log` says so.

## Your own research task

```powershell
python -X utf8 -m autosci init D:/research/my_task
```

Then:
1. Put the code of the current best method in `my_task/baseline/` (it is copied; the original directory is not modified).
2. Describe the problem, benchmarks, metrics and constraints in `problem.md`.
3. In `task.toml`, give the paper (a local text file or an arXiv link) and the evaluation contract (may be left empty for the baseline agent to decide).
4. List the evaluation protocol and data split files under `protected`. Agents may not modify them.
5. Set the budget.

`python -m autosci pause <run directory>` pauses a run at any time. After an interruption, a pause or an exhausted budget, rerunning the same `run` command resumes from the last checkpoint.

### Literature tools

Novelty search, paper download and reference verification have built-in implementations using only the standard library:

| Function | Built-in | Notes |
|---|---|---|
| Novelty search | OpenAlex + arXiv | Without a key, OpenAlex shares a free daily budget per outgoing IP address, which can run out on a busy network. A free key from openalex.org can be put in the environment variable `OPENALEX_API_KEY` |
| Paper full text | The HTML version on arXiv | arXiv only. For other sources, save the full text as a text file and set `task.paper` to its path |
| Reference verification (audit I3) | Title lookup on Crossref, OpenReview and arXiv | About 5 to 10 seconds per reference |

Requests carry only the User-Agent `autosci/<version>`, with no email address or other personal data. `[literature] enabled = false` turns off the built-in search and verification.

To use your own tools instead, put their paths in the user configuration `~/.autosci/config.toml` (or the file named by the environment variable `AUTOSCI_CONFIG`), shared by all tasks:

```toml
[paths]
skills_dir = "D:/my/skills"                         # research method notes (research-ideation, experiments, paper-writing, each with a SKILL.md), referenced in prompts
search_papers = "D:/my/scripts/search_papers.py"    # custom novelty search
fetch_bibtex = "D:/my/scripts/fetch_bibtex.py"      # custom BibTeX lookup and verification
paper_fetch = "D:/my/scripts/paper_fetch.py"        # custom paper download; prints a line TEXT_FILE=<text file path>
```

`python -m autosci doctor` shows which tool each function uses.

### Running experiments on a GPU server

With the serverhub CLI (a tool that manages background jobs on servers over SSH) installed, experiments can run on a server:

```toml
[compute]
runner = "serverhub"
server = "<server name>"   # the name configured in serverhub's servers.json
```

If serverhub is not on PATH, give its full path as `[compute] serverhub` in the user configuration. autosci uploads the workspace, starts the job in the background, polls it and fetches the metrics file. Prepare the experiment environment on the server first: for example, set an `env` that activates a conda environment for that server in servers.json, or name the interpreter in `data_note` or `compute.remote_note` of `task.toml`. On some servers the system Python is called `python3` and lacks the experiment dependencies.

## Safety and trust

- **Only numbers the system measured itself count.** For every idea, the orchestrator reruns the evaluation command and reads the metrics file; what agents report is not trusted.
- **Against metric gaming**, the hashes of protected files are recorded after the baseline is reproduced. An idea that changes them is rejected as a violation and the files are restored. An audit agent also reviews every code change.
- **Coding agents can run arbitrary commands.** The claude backend uses `bypassPermissions`. In Rainy's full-auto mode, file tools write only inside the working directory, but shell commands are not sandboxed. The protection against metric gaming comes from the checks above, not from permissions. Run autosci in a dedicated directory, user account, virtual machine or experiment server, not unattended on a computer holding important data.
- **Integrity audit** (the four checks of the paper):
  - I1: clone the final commit into a clean directory, rerun the full benchmark and compare the numbers.
  - I2: specification check.
  - I3: verify every reference online.
  - I4: compare the method described in the paper with the code, item by item.
- **Budget**: limits in USD and in weighted tokens; the run pauses when either is reached.
- **Network rules**: the shared agent rules forbid changing proxy or network settings and starting WSL. The runner uses the bash that comes with Git and never calls `System32\bash.exe`.

## Cost

The paper reports about 3765 USD (including virtual machines) and 2.5 days per task on average, with Gemini 3.6 Flash and Claude Opus 4.8. autosci's defaults:
- sonnet for planning agents, opus for reviewing and coding;
- loop counts from the paper;
- a total budget of 150 USD, after which the run pauses; raise it as needed.

On real tasks most of the cost comes from the coding and experiment agents and grows with the running time of the experiments. Only single calls have been measured so far: about 0.03 USD for a text call and 0.09 USD for a small coding call. The cost of a full round has not been measured yet.

## Layout

```
autosci/            orchestrator
  pipeline.py         the six stages
  agents.py           mode, model tier and output schema of the 25 agents
  prompts/            one prompt per agent (_common.md holds the shared rules)
  llm.py              model backends: rainy / claude / mock
  runner.py           experiment runners: local / serverhub
  literature.py       built-in literature tools: novelty search, arXiv full text, reference verification
  integrity.py        workspace versions, protected files
  state.py            checkpoints, logs, event stream, cost ledger, pause control
  config.py           defaults (loop counts from Appendix A.2 of the paper)
examples/toy_noisy_labels/   toy task
tests/              pipeline tests (mock backend), Rainy protocol tests, literature tool tests; no network access
docs/               design notes, Rainy interface
```
