# SourceManager

[한국어](README.ko.md)

Version control for Windows in a single file, `sm.exe`. Runs on 64-bit Windows 10 or later. Messages are in Korean.

## Download

Get `sm.exe` from [Releases](https://github.com/yuk7392/SourceManager/releases/latest) and put it in a folder on your `PATH`. Run `sm update` to install a newer version.

## Usage

```powershell
sm init
sm commit -m "First commit"

sm status
sm diff
sm commit -m "Fix the title"
sm undo

sm switch -c new-feature
sm commit -m "Add the new feature"
sm switch main
sm merge new-feature

sm backup E:\backup
sm clone E:\backup\my-project D:\restored
```

## Commands

| Command | What it does |
|---|---|
| `sm init` | Start version control in this folder |
| `sm status` | Show uncommitted changes |
| `sm commit -m "message" [file…]` | Save every changed file, or only the ones you name |
| `sm log [-n count] [<commit>] [-- file…]` | List commits |
| `sm diff [<commit> [<commit>]] [-- file…]` | Show differences line by line |
| `sm show [<commit>]` | Show one commit and what it changed |
| `sm restore <file…> [--from <commit>]` | Return files to an earlier version |
| `sm branch [<name> [<commit>]]` | List or create branches; `-d` deletes one |
| `sm switch <branch>` | Set uncommitted changes aside and switch branches; `-c` creates one first |
| `sm merge <branch>` | Merge a branch into the current one |
| `sm resolve <file…> [--ours\|--theirs]` | Mark conflicted files as resolved |
| `sm ignore <pattern…>` | Add files to leave out to `.smignore`, in `.gitignore` syntax |
| `sm undo` | Undo the last command; `--list` shows what can be undone |
| `sm redo` | Bring back an undone command |
| `sm verify` | Check that the history is intact |
| `sm backup <folder>` | Copy the history to another drive and check it; later runs copy only what is new |
| `sm clone <copy> <new folder>` | Restore a project from a backup |
| `sm update [--check]` | Install the latest version, or only check for one |
| `sm help [command]` | Show how to use a command |

`<commit>` is the start of a commit number, a branch name, `HEAD`, or `HEAD~2`. Add `--json` to commands that show information to get JSON.

## Build

```powershell
cargo build --release
```
