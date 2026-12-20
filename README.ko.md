# SourceManager

[English](README.md)

`sm.exe` 파일 하나로 쓰는 Windows용 버전 관리 도구입니다. Windows 10 이상 64비트에서 동작합니다.

## 받기

[Releases](https://github.com/yuk7392/SourceManager/releases/latest)에서 `sm.exe`를 받아 `PATH`에 있는 폴더에 둡니다. 새 버전은 `sm update`로 받습니다.

## 쓰기

```powershell
sm init
sm commit -m "첫 저장"

sm status
sm diff
sm commit -m "제목 수정"
sm undo

sm switch -c 새기능
sm commit -m "새 기능 추가"
sm switch main
sm merge 새기능

sm backup E:\backup
sm clone E:\backup\my-project D:\restored
```

## 명령

| 명령 | 하는 일 |
|---|---|
| `sm init` | 지금 폴더의 버전 관리를 시작 |
| `sm status` | 저장하지 않은 변경 보기 |
| `sm commit -m "설명" [파일…]` | 바뀐 파일을 모두, 또는 적은 파일만 저장 |
| `sm log [-n 개수] [<기록>] [-- 파일…]` | commit 목록 |
| `sm diff [<기록> [<기록>]] [-- 파일…]` | 줄 단위 차이 |
| `sm show [<기록>]` | commit 하나의 설명과 바뀐 내용 |
| `sm restore <파일…> [--from <기록>]` | 파일을 예전 내용으로 되돌리기 |
| `sm branch [<이름> [<기록>]]` | 브랜치 목록, 만들기. `-d`로 지우기 |
| `sm switch <브랜치>` | 저장하지 않은 변경을 보관하고 브랜치 옮기기. `-c`로 만들며 옮기기 |
| `sm merge <브랜치>` | 다른 브랜치를 지금 브랜치에 합치기 |
| `sm resolve <파일…> [--ours\|--theirs]` | 충돌한 파일을 해결됨으로 표시 |
| `sm ignore <패턴…>` | 저장하지 않을 파일을 `.smignore`에 더하기. `.gitignore`와 같은 문법 |
| `sm undo` | 마지막 명령 취소. `--list`로 취소할 수 있는 명령 보기 |
| `sm redo` | 취소한 명령 되살리기 |
| `sm verify` | 기록이 온전한지 검사 |
| `sm backup <폴더>` | 기록을 다른 드라이브에 복사하고 검사. 두 번째부터는 새 기록만 복사 |
| `sm clone <사본> <새 폴더>` | 백업 사본에서 프로젝트 되살리기 |
| `sm update [--check]` | 새 버전 받기, 또는 있는지만 확인 |
| `sm help [명령]` | 쓰는 법 |

`<기록>`은 commit 번호의 앞부분, 브랜치 이름, `HEAD`, `HEAD~2`로 적습니다. 조회 명령에 `--json`을 붙이면 JSON으로 출력합니다.

## 빌드

```powershell
cargo build --release
```
