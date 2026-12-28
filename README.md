# OmniSync

클라우드 폴더(현재 Google Drive)의 파일을 조건에 맞춰 로컬로 내려받는 Tauri v2 데스크톱 앱.

## 실행

```sh
npm install
npm run tauri dev      # 개발
npm run tauri build    # 배포 번들
cd src-tauri && cargo test
```

Rust(`cargo`)가 PATH에 있어야 한다 (`~/.cargo/bin`).

## 화면 구성

왼쪽 메뉴는 가져오기 → 처리 → 내보내기 흐름을 따른다. 아래쪽 활동 바는 지금 하는 일을 보여 주고, 누르면 기록이 열린다.

| 메뉴 | 내용 |
| --- | --- |
| 보관함 | 모든 규칙이 받은 파일. 제목 · 파일명 · 내용 검색, 녹음 재생, 전사 · 요약 보기, 제목 수정, 다시 만들기 |
| 소스 | 저장소 계정(연결 · 해제)과 동기화 규칙(여러 개, 규칙별 켜기 · 끄기 · 즉시 동기화) |
| 처리 | 전사 엔진 상태 확인, 요약 지시문 |
| 내보내기 | Slack · 메일 전송 대상, 승인 대기, 전송 기록, 로컬 API |
| 설정 | 버전과 업데이트 확인 |

## 지원하는 소스

| 소스 | 연결 | 가져올 곳 지정 |
| --- | --- | --- |
| Google Drive | OAuth 로그인 (아래) | 폴더 ID · URL 입력 또는 `찾아보기`로 폴더 선택 |
| 이 Mac의 폴더 | 없음 | 폴더 선택. Dropbox · OneDrive · iCloud Drive가 Mac에 동기화해 둔 폴더, 외장 · 네트워크 드라이브 |

Dropbox · OneDrive · S3를 API로 직접 연결하는 것은 아직 없다 (`소스`에 "준비 중"으로 표시).

## 저장소 계정 연결 (Google Drive)

1. Google Cloud Console :: 프로젝트 생성 → Google Drive API 사용 설정
2. OAuth 동의 화면 구성 (테스트 사용자에 본인 계정 추가)
3. 사용자 인증 정보 → OAuth 클라이언트 ID → 유형 **데스크톱 앱**
4. 앱의 `소스` → `계정 추가` → Google Drive → 클라이언트 ID / Secret 입력 → 로그인

권한 범위는 `drive.readonly`. 계정마다 ID · Secret · refresh token을 OS 키체인(`omni-sync` / `account:<id>`, 첫 계정은 `gdrive`)에만 저장한다. 두 번째 Google 계정은 입력란을 비우면 첫 계정의 클라이언트로 로그인한다.

## 구조

| 경로 | 역할 |
| --- | --- |
| `src-tauri/src/connectors/mod.rs` | `StorageConnector` trait, `providers()` · `create()` (새 저장소 등록 지점) |
| `src-tauri/src/connectors/gdrive.rs` | Google Drive :: OAuth2(루프백 + PKCE), 목록, 폴더 찾아보기, 변경 확인, 다운로드/Export |
| `src-tauri/src/connectors/local.rs` | 이 Mac의 폴더 :: 목록, 복사 |
| `src-tauri/src/core/sync.rs` | 커넥터 무관 동기화 엔진 :: 경로 계획, 중복 방지, 전사 · 요약 작업 |
| `src-tauri/src/core/transcribe.rs` | NotebookLM CLI로 전사 · 제목 · 요약, 엔진 상태 확인 |
| `src-tauri/src/db.rs` | SQLite :: `accounts`, `sync_rules`, `items`, `recordings`, `destinations`, `deliveries`, `activity`, `settings` (`PRAGMA user_version`으로 구조 변경 관리) |
| `src-tauri/src/files.rs` · `api.rs` | 보관함 조회, 로컬 HTTP API |
| `src-tauri/src/deliver.rs` | Slack · 메일 전송, 메시지 구성 |
| `src-tauri/src/lib.rs` | Tauri 커맨드, 트레이, 규칙별 스케줄러 |
| `src/App.tsx` 외 | 화면 :: `Library` · `Sources` · `Processing` · `Export` · `Api` · `Activity` · `Updater` |

새 저장소 추가 :: `connectors/<name>.rs`에 trait 구현 → `providers()`에 설명 추가, `create()`에 한 줄. 화면과 `core/`는 수정하지 않는다 (연결 입력란과 원격 위치 이름은 `Provider`가 알려 준다).

데이터 구조를 바꾸는 업데이트는 바꾸기 전 DB를 `omni-sync.db.v<이전 버전>.bak`으로 남긴다.

## 자동 동기화

- 규칙마다 따로 돈다. 꺼 둔 규칙은 자동 · 전체 동기화에서 빠진다
- 규칙의 `자동 동기화 주기`가 지나면 Drive 변경 목록(`changes.list`)을 요청 1회로 확인
- 대상 폴더(하위 포함)에 추가 · 수정이 있을 때만 동기화 실행, 없으면 건너뜀
- 앱 시작 후 첫 주기, 규칙 변경 후, 직전 동기화 실패 후에는 전체 조회
- 로컬에서 지운 파일은 원격에 변경이 생기거나 `지금 동기화`를 누를 때 다시 받는다

## 음성 자동 전사 · 요약

규칙의 `음성 자동 전사 · 제목 생성`을 켜면 음성 파일(m4a · mp3 · wav 등) 옆에 전사문(`memo.m4a.txt`)을, `요약 생성`까지 켜면 요약(`memo.m4a.summary.md`)을 만든다. 0.1.7까지 쓰던 이름(`memo.txt`)은 앱이 자동으로 옮긴다. `보관함`에서 파일을 눌러 읽을 수 있다.

```sh
uv tool install "notebooklm-py[browser]"
notebooklm login
```

- 비공식 CLI [notebooklm-py](https://github.com/teng-lin/notebooklm-py) 사용 :: Google이 내부 동작을 바꾸면 멈출 수 있다
- 흐름 :: 노트북 `OmniSync 전사`에 업로드 → 전사문 저장 → 요약 질문 → 올린 파일 삭제
- 전사문만 있고 요약이 없으면 음성 대신 전사문 텍스트를 올려 요약만 만든다
- 전사문 · 요약이 없는 음성은 다음 동기화 때 다시 시도한다 (옵션을 켜기 전에 받은 파일 포함)
- 요약 지시문은 `처리` 메뉴에서 수정하며 모든 규칙에 적용된다. 이미 만든 요약은 바뀌지 않으며, `보관함`의 `요약 다시 만들기`로 새로 만든다 (성공한 뒤에만 기존 결과를 교체)
- 원본 녹음을 다시 내려받으면 그 녹음의 전사문 · 요약 · AI 제목은 지우고 새로 만든다
- 처리 후 NotebookLM에 남은 업로드는 다음 처리 시작 때 지운다
- 실패한 녹음은 30분 뒤부터 간격을 두 배씩 늘려 다시 시도한다 (최대 하루). `보관함`의 `다시 시도`는 바로 실행한다
- 동기화 자체가 실패하면(로그인 만료 · 저장 폴더 없음) 자동 동기화 간격을 두 배씩 늘린다 (최대 6시간). 인터넷이 끊긴 경우는 2분 뒤부터 다시 확인한다
- 앱을 켠 뒤 1분, Mac이 잠에서 깬 직후에 밀린 자동 동기화를 실행한다
- 원격에서 이름만 바뀐 파일, 규칙의 저장 폴더 · 폴더 구조 변경은 다시 받지 않고 기존 파일과 전사 · 요약 · 제목을 옮긴다
- 로그인 세션이 만료되면 로그에 `전사 불가`가 남는다 → `notebooklm login` 다시 실행

## 추가 질문

- `보관함`에서 녹음을 고르고 `질문` 탭에 물으면 NotebookLM이 그 녹음의 전사문을 근거로 답한다. 이어지는 질문은 앞의 대화를 기억한다
- 첫 질문 때 전사문을 녹음 전용 노트북(`OmniSync 질문 :: 제목`)에 올린다. 전사 · 요약용 업로드와 달리 이 노트북은 자동으로 지우지 않는다
- `세션 삭제`를 누르면 NotebookLM에서 노트북을 지운다. 그 뒤로는 그 녹음에 질문할 수 없고, 주고받은 내용은 이 Mac에 남는다
- NotebookLM의 노트북 개수 제한(무료 계정 100개)에 포함되므로, 다 쓴 세션은 지우는 것이 좋다

## 제목

- 전사할 때 NotebookLM이 내용 기준으로 제목을 붙인다 (요약과 같은 질문으로 함께 받음)
- `보관함`에서 `제목 수정`으로 바꿀 수 있다. 직접 쓴 제목은 다시 전사해도 유지되고, 비우면 AI 제목으로 돌아간다
- 제목은 앱 DB에 저장한다. 실제 파일 이름은 바꾸지 않는다

## Slack · 메일 · Mate로 보내기

`내보내기` 메뉴에서 전송 대상을 추가하면, 동기화 중 요약이 새로 만들어진 녹음의 제목과 요약을 보낸다.

- Slack :: 채널의 Incoming Webhook 주소 (`https://hooks.slack.com/…`만 허용)
- 메일 :: SMTP 서버 (포트 465는 TLS, 그 외는 STARTTLS). Gmail은 앱 비밀번호 사용
- Mate :: 서버 주소와 개인 API 토큰(`qmr_…`)을 넣으면 `POST {주소}/meetings/import`로 제목 · 요약 · 전사 전문 · 녹음 시각을 보낸다. Mate가 맞는 프로젝트를 골라 넣고, 그 결과가 전송 기록에 남는다. `연결 확인`은 토큰만 확인하고(`GET {주소}/me`) 녹음은 보내지 않는다. 앱이 내려받은 녹음만 보낼 수 있고 본문 4MB를 넘으면 보내지 않는다
- 전송 방식 :: `확인 후 전송`(기본, 승인 대기에서 미리보기 후 보냄) 또는 `자동 전송`(시험 전송이 성공한 대상만 선택 가능)
- 대상마다 적용할 규칙을 고를 수 있고, 전사문 전체는 따로 켜야 함께 보낸다
- 같은 녹음을 같은 대상에 자동으로 두 번 보내지 않는다. 요약을 다시 만들어도 다시 보내지 않으며, 다시 보내려면 `다시 보내기`를 누른다
- 일시적인 실패는 1 · 2 · 4 · 8분 뒤 다시 시도하고, 주소 오류 · 권한 오류는 멈춘 뒤 `실패`로 표시한다
- 전송 도중 앱이 꺼지면 `결과 불명`으로 남기고 자동으로 다시 보내지 않는다
- Webhook 주소와 SMTP 비밀번호는 OS 키체인(`omni-sync` / `destination:<id>`)에 보관한다
- 보관함에서 녹음을 골라 `보내기`로 바로 보낼 수도 있다

## 로컬 API

`내보내기` 메뉴에서 켠다. 127.0.0.1에서만 열리고, 조회 전용이며, 앱이 켜져 있을 때만 응답한다.

```sh
curl -H "Authorization: Bearer $TOKEN" http://127.0.0.1:47615/v1/recordings
```

| 요청 | 내용 |
| --- | --- |
| `GET /v1/recordings` | 목록 :: `?q=검색어`, `?since=2026-12-23T00:00:00Z` |
| `GET /v1/recordings/{id}` | 제목 · 전사 · 요약 전체 |
| `GET /v1/recordings/{id}/transcript` | 전사문 (`text/plain`) |
| `GET /v1/recordings/{id}/summary` | 요약 (`text/markdown`) |
| `GET /v1/health` | 동작 확인, 앱 버전 |

- 인증 :: 모든 요청에 `Authorization: Bearer <토큰>`. 토큰은 OS 키체인에 보관하고 `내보내기` 메뉴에서 복사 · 재발급
- 이 Mac의 폴더에서 가져온 녹음은 `id`가 파일 경로라 주소에 넣을 수 없으므로 `item_id`로 조회한다
- `id` :: 저장소의 파일 ID. 앱이 내려받은 음성만 나오며, 모든 규칙의 녹음이 함께 나온다
- `item_id` · `source` :: 앱 내부 ID와 받은 규칙. 같은 파일을 여러 규칙이 받으면 `id`가 겹치므로 `item_id`로 조회한다 (`/v1/recordings/{item_id}`)
- 오류 :: `{"error": {"code", "message"}}` 형식. 401 `unauthorized`, 403 `forbidden_host`, 404 `not_found` · `not_ready`, 400 `invalid_since`

## 알림 · 자동 실행 · 로그인 만료

`설정` 메뉴에서 켜고 끈다.

- 자동 실행 :: 로그인하면 창 없이 메뉴 막대에서 시작한다 (LaunchAgent, `--hidden` 인자)
- 알림 :: 새 파일과 요약, 전송 승인 대기, 로그인 만료, 전송 실패. 녹음 내용은 넣지 않고, 창을 보고 있을 때는 보내지 않는다
- Google 로그인 만료 (`invalid_grant`) :: 죽은 토큰을 지워 계정을 "연결되지 않음"으로 표시하고, 상단 안내와 알림으로 다시 연결하게 한다. OAuth 클라이언트가 "테스트" 상태면 7일마다 일어난다
- NotebookLM 로그인 만료 :: 상단 안내와 `처리` 메뉴 표시. `notebooklm login` 후 `다시 확인`을 누르면 사라진다
- 규칙의 `로컬에서 지운 파일은 다시 받지 않기` :: 켜면 지운 파일을 다시 내려받지 않는다. 원격에서 파일이 바뀌면 새로 받는다

## 릴리스 · 자동 업데이트

```sh
# 1. src-tauri/Cargo.toml 의 version 올리고 커밋
# 2. 빌드 · 서명 · 태그 · GitHub Release 게시
scripts/release.sh
```

- 버전 원본 :: `src-tauri/Cargo.toml`
- 앱 서명 :: 자체 서명 인증서 `OmniSync Code Signing` (로그인 키체인). 릴리스마다 같은 서명이라 업데이트 뒤에도 macOS가 키체인 접근을 다시 묻지 않는다. 백업은 `~/.tauri/omni-sync-codesign.p12` (암호 `~/.tauri/omni-sync-codesign.pass`)이며, 다른 Mac에서 릴리스하려면 이 인증서를 가져와야 한다. Apple 공증은 아니므로 다른 Mac에서 처음 열 때 Gatekeeper 경고는 그대로 뜬다
- 업데이트 서명 키 :: `~/.tauri/omni-sync.key` (저장소에 넣지 않는다. 분실 시 기존 설치본은 업데이트 불가)
- 앱 헤더의 버전 표시를 누르면 최신 릴리스를 확인하고, 새 버전이 있으면 릴리스 노트와 `지금 업데이트` 버튼이 나온다 (다운로드 → 설치 → 동기화가 없을 때 재시작)
- 창을 열 때와 6시간마다 자동으로 확인해 새 버전을 알린다. 설치는 사용자가 누를 때만 한다
- 릴리스 노트 :: 직전 태그 이후 커밋 제목 (`chore` 제외)
- 현재 스크립트는 빌드한 Mac의 아키텍처 하나만 게시한다
