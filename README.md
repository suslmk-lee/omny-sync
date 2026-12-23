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

## Google OAuth 준비

1. Google Cloud Console :: 프로젝트 생성 → Google Drive API 사용 설정
2. OAuth 동의 화면 구성 (테스트 사용자에 본인 계정 추가)
3. 사용자 인증 정보 → OAuth 클라이언트 ID → 유형 **데스크톱 앱**
4. 앱의 계정 카드에 클라이언트 ID / Secret 입력 → `Google 계정 연결`

권한 범위는 `drive.readonly`. ID · Secret · refresh token은 OS 키체인(`omni-sync` / `gdrive`)에만 저장된다.

## 구조

| 경로 | 역할 |
| --- | --- |
| `src-tauri/src/connectors/mod.rs` | `StorageConnector` trait, `registry()` (새 스토리지 등록 지점) |
| `src-tauri/src/connectors/gdrive.rs` | Google Drive :: OAuth2(루프백 + PKCE), 목록, 다운로드/Export |
| `src-tauri/src/core/sync.rs` | 커넥터 무관 동기화 엔진 :: 경로 계획, 중복 방지, 임시 파일 후 rename |
| `src-tauri/src/db.rs` | SQLite :: `sync_rules`, `downloads` |
| `src-tauri/src/lib.rs` | Tauri 커맨드, 트레이, 주기 스케줄러 |
| `src/App.tsx` | 관리 UI |

새 스토리지 추가 :: `connectors/<name>.rs`에 trait 구현 → `registry()`에 한 줄 등록. `core/`는 수정하지 않는다.

## 자동 동기화

- 규칙의 `자동 동기화 주기`가 지나면 Drive 변경 목록(`changes.list`)을 요청 1회로 확인
- 대상 폴더(하위 포함)에 추가 · 수정이 있을 때만 동기화 실행, 없으면 건너뜀
- 앱 시작 후 첫 주기, 규칙 변경 후, 직전 동기화 실패 후에는 전체 조회
- 로컬에서 지운 파일은 원격에 변경이 생기거나 `지금 동기화`를 누를 때 다시 받는다

## 릴리스 · 자동 업데이트

```sh
# 1. src-tauri/Cargo.toml 의 version 올리고 커밋
# 2. 빌드 · 서명 · 태그 · GitHub Release 게시
scripts/release.sh
```

- 버전 원본 :: `src-tauri/Cargo.toml`
- 업데이트 서명 키 :: `~/.tauri/omni-sync.key` (저장소에 넣지 않는다. 분실 시 기존 설치본은 업데이트 불가)
- 앱은 시작 시와 6시간마다 `releases/latest/download/latest.json`을 확인해 새 버전을 설치하고, 동기화가 없을 때 재시작한다
- 현재 스크립트는 빌드한 Mac의 아키텍처 하나만 게시한다
