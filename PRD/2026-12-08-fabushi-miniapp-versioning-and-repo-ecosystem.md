# PRD：Fabushi 跨平台小程序版本管理、云端修订树、发布渠道回滚与 Remix 生态体系

- **文档日期**：2026-12-08
- **目标发布基线**：
  - 主仓库 `bhrumom/gpui-fabushi`：`v2.21.0` → **`v2.22.0`**（Layer-1 内核 `fabushi_harness::apps`、协议层 `gpui_telegram_proto`、服务端 DB Migration **v61** 与 `/api/v1/fabushi/apps/*` 路由、客户端、CLI、桌面端 Studio UI、移动端 UniFFI 与 Swift/Kotlin SDK）
  - 扩展仓库 `fabushi-extension/fabushi-Extension`：`v0.2.0` → **`v0.3.0`**（Chrome MV3 扩展 `MiniAppStudioPanel`、在线文件树/Diff/修订编辑、沙盒热预览、渠道回滚、GitHub 联动、Remix/Fork 与 E2EE 密钥同步）
- **状态**：架构契约已锁定，与全仓 DTO / Layer-1 / UniFFI / Extension 1:1 对齐
- **治理依据**：严格遵循根目录 [`AGENTS.md`](../AGENTS.md) 四层单一内核架构、品牌铁律（对外统一 `Fabushi`）与 6 条工程保护红线；承接 [`PRD/2026-12-06-fabushi-installable-miniapp-ecosystem.md`](2026-12-06-fabushi-installable-miniapp-ecosystem.md)、[`PRD/2026-12-06-fabushi-ai-native-miniapp-ecosystem.md`](2026-12-06-fabushi-ai-native-miniapp-ecosystem.md) 与 [`PRD/2026-12-07-fabushi-miniapp-auth-and-payments.md`](2026-12-07-fabushi-miniapp-auth-and-payments.md)

---

## 1. 背景与核心目标

### 1.1 现状缺口

既有 `.fapp` 可安装小程序体系已完成打包签名、A/B 双槽安装、两阶段审查（Stage-1 确定性 SAST + Stage-2 本地官方 AI Review 签名证明）及商店提交流程（Server DB Migration `v54`/`v59`/`v60`），但在持续版本迭代与跨端协同场景下存在五大结构性缺口：

1. **缺乏跨端同源源码版本管理**：Desktop/CLI 在本地 `~/.fabushi/miniapp-studio/<slug>` 中协作开发，但移动端（iOS/Android 无 `git` 二进制且受 Apple App Store 3.3.2 限制）与 Chrome MV3 浏览器扩展无法对同一个小程序执行在线编辑、Diff、回退与草稿预览。
2. **缺乏发布渠道与零重审瞬时回滚**：`fapp_packages` 虽已锁定已发布版本不可变，但缺少 `stable` / `beta` 发布渠道指针，线上新版本回归时无法零 AI Token 毫秒级切回已审核的旧版本。
3. **打包面与更新审查效率风险**：本地项目引入 `.git/` 或构建缓存（`node_modules/`、`target/`、`__pycache__/`、`.DS_Store`）时，`package.rs` 尚无统一排除与阻断清单；微调版本每次将全量源码送入 Stage-2 LLM 消耗过高用户 Token 配额。
4. **开发者签名密钥无法安全跨端漫游**：`DeveloperSigningKeyStore` 当前仅绑单机 OS Keyring / `0600` 文件；同一开发者在手机、扩展、第二台电脑或 GitHub Actions 上发布更新时容易发生公钥漂移，破坏消费端 TOFU 钉扎。
5. **缺少 GitHub 工程闭环与社区 Remix/Fork 飞轮**：专业开发者需要 GitHub 绑定与 Actions 自动发布（`fabushi app publish`），社区创作者需要一键基于开源小程序 Remix/Fork 迭代并保留血统溯源。

### 1.2 核心架构目标

构建“**本地真 Git + 云端内容寻址修订树**”双模统一版本引擎：
- **一次开发，全端接力**：Desktop/CLI、iOS/Android（UniFFI 零 `git` 二进制、100% 合规 Apple 3.3.2）、Web/Chrome MV3 扩展无缝编辑、预览、Diff、非破坏性回退、SemVer 升级、预检、审查与发布同一个 MiniApp。
- **Fail-Closed 安全不变式**：打包与校验双层阻断 `.git/` 与构建/密钥垃圾；已发布版本永久不可变；渠道回滚零重审且受消费端 Permission Diff Gate 保护；开发者 Ed25519 私钥经现有 `UserVault` 端到端加密同步，服务端零明文，密钥不可用时绝不退化为内存密钥。

---

## 2. 四层架构落位与红线合规

### 2.1 四层单一内核模块落位

严格遵循 `AGENTS.md` “单一内核，严禁平行造轮子”及单文件行数棘轮（`crates/fabushi_harness/src/**/*.rs` 每文件严格 **≤ 800 行**）：

```mermaid
flowchart TB
    subgraph L3["Layer 3 — 统一多端接入面"]
        Desktop["gpui_telegram_desktop\n(Studio 版本时间轴 / Diff / 渠道回滚 / GitHub / Remix\n严守 R5 9 个布局常量不变)"]
        Server["gpui_telegram_server\n(Migration v61: miniapp_repo_store.rs\nroutes/{fapp_repos,fapp_apps,user_vault}.rs)"]
        CLI["gpui_telegram_cli\n(fabushi app repo|bump|channel|fork|key|publish\n严禁依赖 gpui_telegram_desktop)"]
        Mobile["Mobile Native Host (iOS SwiftUI + Android Compose)\n(sdk/mobile/{uniffi,ios,android} — 零 git / 零 JIT)"]
        Ext["fabushi-Extension v0.3.0 (Chrome MV3)\n(MiniAppStudioPanel.tsx + MiniAppHost.tsx 沙盒热预览\n+ miniapp_preview_bundler.ts + server_api.ts)"]
    end

    subgraph L2["Layer 2 — 规范协议与客户端"]
        Proto["gpui_telegram_proto\n(miniapp_repo_contracts.rs + miniapp_package_contracts.rs\nminiapp_submission_contracts.rs + user_vault.rs)"]
        Client["gpui_telegram_client\n(MiniApp Repo / Channel / Fork REST 客户端)"]
    end

    subgraph L1["Layer 1 — 唯一内核: crates/fabushi_harness::apps (每文件 <= 800L)"]
        Repo["apps/repo.rs\n(MiniAppRevisionTree, compute_tree_diff, bump_semver,\npack_preview_fapp, pack_signed_store_fapp)"]
        RepoGit["apps/repo_git.rs\n(本地真 Git 检查点/标签/回退/GitHub Actions 模板与远端推送)"]
        RepoVault["apps/repo_vault.rs + reviewer_keys.rs\n(E2EE 开发者 Ed25519 密钥 UserVault 信封与 Fail-Closed 导入)"]
        PackRev["扩展: package.rs / manifest.rs / manifest_validation.rs /\nsubmission_scaffold.rs / reviewer.rs / mobile_ffi.rs"]
    end

    subgraph L0["Layer 0 — 纯底座"]
        Policy["crates/browser-policy\n(verify_within_root + SafeHttpPolicy SSRF 护栏)"]
        Core["crates/opencode_core\n(#![forbid(unsafe_code)] 原子落盘原语)"]
    end

    Desktop --> Repo
    Desktop --> RepoGit
    Desktop --> RepoVault
    Desktop --> Client
    CLI --> Repo
    CLI --> RepoGit
    CLI --> RepoVault
    CLI --> Client
    Mobile -->|"UniFFI (mobile_ffi.rs)"| PackRev
    PackRev --> Repo
    PackRev --> RepoVault
    Server --> Repo
    Server --> PackRev
    Server --> Proto
    Server --> Policy
    Client --> Server
    Ext -.->|"同构 /api/v1/fabushi/apps/* + UserVault E2EE"| Server
    RepoGit --> Policy
    RepoGit --> Core
```

### 2.2 六条工程保护红线合规核查

| 红线 | 合规强制措施 |
|---|---|
| **红线 1 (`inherited/`)** | 零修改 `inherited/` 下 194 条锁定路径；保留 6 个 workspace crate 依赖与 5 个 crate `use` 引用。 |
| **红线 2 (3,441 Ledger)** | 严禁删除或改名任何既有导出 `pub` 符号；所有结构体新字段均带 `#[serde(default)]` 与 `skip_serializing_if` 向后兼容。 |
| **红线 3 (Gate 6.7)** | 不触碰 `acp/tasks/mcp/computer/talk` 真实包装与 `gpui_telegram_desktop` / `dist/GPUI Telegram.app` 发布锚点。 |
| **红线 4 (R1–R6 & H1–H7)** | `crates/fabushi_harness/src/apps/*.rs` 每文件严格 **≤ 800 行**（`mobile_ffi.rs` 逼近上限时通过 `#[path = "mobile_ffi_authoring.rs"] mod authoring;` 拆分）；全仓零 `#![allow(dead_code)]`/`#![allow(unused)]`；CLI 零依赖 `gpui_telegram_desktop`（H5）；严禁 `InMemoryKeyringProvider` 生产退化（H3）；保留 `server.rs` 支付鉴权（R3）与桌面 9 个布局 `pub const`（R5）；`user_vault.rs` 中的 `DEVICE_SYNC_CODE_DOMAIN_V1` 字节串严禁修改。 |
| **红线 5 (`TEST_*.md`)** | `TEST_INFRA.md` 与 `TEST_READY.md` 严格 append-only。 |
| **红线 6 (`browser-policy`)** | 严禁修改 `crates/browser-policy/Cargo.toml` 或引入 `{ workspace = true }`。 |

---

## 3. 双模心智模型：本地真 Git + 云端内容寻址修订树

### 3.1 跨平台无缝协同矩阵

| 端侧载体 | 版本工作区模型 | 核心能力闭环 | 平台与合规约束 |
|---|---|---|---|
| **Desktop (GPUI) & CLI** | **本地真 Git**（`~/.fabushi/miniapp-studio/<slug>/.git`）**+ 云端修订树双向同步** | `scaffold_miniapp_project` 自动初始化 `.git` 与 `.gitignore`；每次编辑/Bot 协作落盘创建本地 Git 检查点并打 `v<semver>` Tag；通过 `commit`/`pull` 与云端修订树保持 `tree_sha256` 一致；支持一键配置并推送 GitHub 远端。 | `browser_policy::verify_within_root` 路径禁锢；子进程最小环境变量白名单 + 超时隔离 + `git` 缺失时优雅降级返回 `Ok(None)`（仍可纯云端工作）。 |
| **Mobile (iOS SwiftUI / Android Kotlin)** | **纯云端内容寻址修订树 + UniFFI 纯 Rust 内核（`FabushiMobileAppCore`）** | 通过 REST 读写云端文件树/修订/Diff/回退；通过 `install_preview_package` 将草稿包安装至隔离预览命名空间；通过 `compute_tree_diff_json`、`bump_manifest_version_json`、`run_preflight_fapp_json`、`build_and_sign_fapp_from_tree` 在端侧离线完成 Diff、预检与签名。 | **零 `git` 二进制、零子进程、零 JIT**，便携 WASM 走纯 Rust 解释器，100% 合规 **Apple App Store Guideline 3.3.2**。 |
| **Web / Chrome MV3 Extension (`v0.3.0`)** | **纯云端内容寻址修订树 + 沙盒 iframe 热预览 + IndexedDB A/B 槽** | 在 `MiniAppStudioPanel` 中在线编辑文件、提交云端修订（带乐观锁）、查看逐行 Unified Diff 与权限差分、一键回退、自动升级 SemVer、切换 `stable`/`beta` 渠道与瞬时回滚、一键 Remix/Fork；在 `MiniAppHost` 中通过 `sandbox="allow-scripts"` 内联渲染草稿热预览。 | 无需本地磁盘或 Git；`miniapp_preview_bundler.ts` 强制防 XSS 与路径穿越；E2EE 密钥在 WebCrypto 会话态解密，绝不落明文。 |

### 3.2 内容寻址与规范目录树契约（`fabushi_harness::apps::repo`）

1. **内容寻址 Blob**：文件唯一键为 `sha256 = lowercase_hex(SHA-256(bytes))`，写入 `miniapp_blobs` 自动跨修订、跨 Fork 去重。
2. **规范修订树（`MiniAppRevisionTree`）**：
   - 内存中以 `BTreeMap<String, Vec<u8>>` 按 POSIX 相对路径 UTF-8 升序维护全部内容文件（排除 `integrity.sha256`、`signature.ed25519` 以及 `is_excluded_package_entry` 命中的 VCS/构建产物，保留 `manifest.json`）。
   - `tree_sha256 = lowercase_hex(SHA-256(sorted "<sha256>  <path>\n"))`，与 `.fapp` 归档内 `integrity.sha256` 语义 1:1 同构。
   - **硬上限继承 `.fapp` 规范**：单修订最多 **1,024** 文件、单文件 ≤ **32 MiB**、总未压缩体积 ≤ **128 MiB**；禁止绝对路径、`..`、`\`、NUL 字节与符号链接。
3. **纯 Rust 差分引擎（`compute_tree_diff`）**：
   - 计算 `Added` / `Modified` / `Removed` 文件清单、有界行级 Unified Diff（防大文件 OOM）、`lines_added`/`lines_removed`、调用 `compute_permission_diff` 输出 `added_capabilities`/`removed_capabilities`/`added_hosts`/`requires_permission_approval`，并生成 `draft_release_notes`。

### 3.3 服务端数据库 Schema：Migration **v61**（`MIGRATION_V61_MINIAPP_REPOS_AND_CHANNELS`）

当前最新迁移为 `v60`（`crates/gpui_telegram_server/src/db/migrations.rs`），本次新增增量迁移 **`v61`**（位于 `crates/gpui_telegram_server/src/db/miniapp_repo_store.rs`），全量使用 SQLite `STRICT` 表：

```sql
-- 1. 小程序源码仓库元数据、GitHub 绑定与 Remix 血统表
CREATE TABLE IF NOT EXISTS miniapp_repos (
    app_id TEXT PRIMARY KEY,
    slug TEXT NOT NULL,
    owner_user_id INTEGER NOT NULL,
    default_branch TEXT NOT NULL DEFAULT 'main',
    head_rev_id TEXT,
    repository_url TEXT,                     -- 可选公开 HTTPS GitHub 仓库地址
    allow_remix INTEGER NOT NULL DEFAULT 0,  -- 1 允许社区一键 Remix/Fork
    forked_from_app_id TEXT,
    forked_from_version TEXT,
    forked_from_author_name TEXT,
    pinned_publisher_pubkey_hex TEXT,        -- 首次发布后钉扎的 64-hex Ed25519 公钥
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_repos_owner
    ON miniapp_repos(owner_user_id, updated_at_ms DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_repos_forked_from
    ON miniapp_repos(forked_from_app_id);

-- 2. 内容寻址 Blob 去重存储表
CREATE TABLE IF NOT EXISTS miniapp_blobs (
    sha256 TEXT PRIMARY KEY,
    size_bytes INTEGER NOT NULL,
    mime_type TEXT NOT NULL DEFAULT 'application/octet-stream',
    is_binary INTEGER NOT NULL DEFAULT 0,
    content_bytes BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

-- 3. 不可变云端修订历史表
CREATE TABLE IF NOT EXISTS miniapp_revisions (
    rev_id TEXT PRIMARY KEY,                 -- 格式 "rev_<uuid_simple>"
    app_id TEXT NOT NULL,
    parent_rev_id TEXT,                      -- 仅首提交可为 NULL
    branch TEXT NOT NULL DEFAULT 'main',
    message TEXT NOT NULL DEFAULT '',
    author_kind TEXT NOT NULL DEFAULT 'user',-- user | bot | github | system
    author_user_id INTEGER NOT NULL,
    tree_sha256 TEXT NOT NULL,
    tree_json TEXT NOT NULL,                 -- 规范排序 JSON 数组 [MiniAppTreeEntryDto]
    file_count INTEGER NOT NULL DEFAULT 0,
    release_version TEXT,                    -- 若该修订对应已发布版本，记录 SemVer
    release_channel TEXT,                    -- 可选 'stable' | 'beta'
    created_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_revisions_app_created
    ON miniapp_revisions(app_id, created_at_ms DESC, rowid DESC);
CREATE INDEX IF NOT EXISTS idx_miniapp_revisions_parent
    ON miniapp_revisions(app_id, parent_rev_id);

-- 4. 发布渠道指针表（stable / beta 原子切换与零重审瞬时回滚）
CREATE TABLE IF NOT EXISTS miniapp_channel_pointers (
    app_id TEXT NOT NULL,
    channel TEXT NOT NULL,                   -- 仅允许 'stable' | 'beta'
    version TEXT NOT NULL,                   -- 必须指向 fapp_packages 中 status='published' 的不可变版本
    previous_version TEXT,                   -- 上一个版本，用于审计与快速回退提示
    reason TEXT NOT NULL DEFAULT '',
    updated_by_user_id INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (app_id, channel)
) STRICT;
CREATE INDEX IF NOT EXISTS idx_miniapp_channel_pointers_app
    ON miniapp_channel_pointers(app_id, updated_at_ms DESC);
```

> **存量数据无痛兼容**：`v61` 之前已发布到 `fapp_packages` 的应用若尚无 `miniapp_channel_pointers` 行，目录查询自动以最高 SemVer 的 `published` 版本作为默认 `stable` 指针；若尚无 `miniapp_repos` 行，所有者首次调用 `GET /repo` 或 `POST /repo/commits` 时可从最新已发布 `.fapp` 包按需冷启动初始化根修订。

---

## 4. 锁定 Wire API 契约（`/api/v1/fabushi/apps/*`）

所有新增 DTO 统一定义于 `crates/gpui_telegram_proto/src/miniapp_repo_contracts.rs`（以及对 `miniapp_package_contracts.rs`、`miniapp_submission_contracts.rs` 的严格向后兼容增量字段），全部使用 `#[serde(rename_all = "camelCase")]`。写接口与私有源码读取强制 `AuthBearer` 鉴权（严禁 `UserId(10001)` 回退）且校验 `owner_user_id == auth.user_id || is_admin`。

### 4.1 Repo、修订树、渠道、GitHub 与 Remix 端点表

| 方法与路径 | 鉴权 | 核心请求 / 查询参数 | 锁定响应 DTO 与状态码 |
|---|---|---|---|
| `GET /api/v1/fabushi/apps/{app_id}/repo` | `AuthBearer`（`allowRemix=true` 公开可读） | — | `200 JSON`: `MiniAppRepoInfoDto`（`appId`, `slug`, `ownerUserId`, `defaultBranch`, `headRevId`, `activeStableVersion`, `activeBetaVersion`, `repositoryUrl`, `allowRemix`, `forkedFrom`, `revisionCount`, `updatedAt`） |
| `GET /api/v1/fabushi/apps/{app_id}/repo/revisions` | `AuthBearer`（`allowRemix=true` 公开可读） | `?limit=50` | `200 JSON`: `MiniAppRevisionsResponse`（`appId`, `headRevId`, `revisions: [MiniAppRevisionDto]`） |
| `GET /api/v1/fabushi/apps/{app_id}/repo/tree` | `AuthBearer`（`allowRemix=true` 公开可读） | `?rev_id=<id>&include_content=true` | `200 JSON`: `MiniAppTreeResponse`（`appId`, `revId`, `treeSha256`, `manifestJson`, `entries: [MiniAppTreeEntryDto]`, `files: [MiniAppFileContentDto]`） |
| `GET /api/v1/fabushi/apps/{app_id}/repo/diff` | `AuthBearer`（`allowRemix=true` 公开可读） | `?from=<revId\|ver>&to=<revId\|ver>` | `200 JSON`: `MiniAppDiffResponse`（`files: [MiniAppFileDiffDto]`, `totalAdded`, `totalRemoved`, `addedCapabilities`, `removedCapabilities`, `addedHosts`, `requiresPermissionApproval`, `suggestedReleaseNotes`） |
| `POST /api/v1/fabushi/apps/{app_id}/repo/commits` | `AuthBearer` (Owner/Admin) | `MiniAppCommitRequest`（含**乐观锁 `expectedParentRevId`**、`branch?`、`message`、`authorKind`、`upserts`、`deletes`） | `201 JSON`: `MiniAppCommitResponse { repo, revision, previewUrl }`；**头指针不匹配返回 `409 Conflict`**（`error: "revision_conflict"`, `currentHeadRevId`） |
| `POST /api/v1/fabushi/apps/{app_id}/repo/revert` | `AuthBearer` (Owner/Admin) | `MiniAppRevertRequest { targetRevId, expectedParentRevId?, message? }` | `201 JSON`: `MiniAppCommitResponse`（**非破坏性回退**：复制 `targetRevId` 目录树为全新 `head` 修订，保留完整历史） |
| `GET /api/v1/fabushi/apps/{app_id}/repo/preview.fapp` | `AuthBearer` (Owner/Admin) | `?rev_id=<id>`（省略取 `headRevId`） | `200 Binary`: 确定性无签 `localDev` `.fapp` 归档（`Content-Type: application/vnd.fabushi.app+zip`, `X-Fabushi-Package-Sha256`, `Cache-Control: private, no-store`） |
| `POST /api/v1/fabushi/apps/{app_id}/repo/bump-version` | `AuthBearer` (Owner/Admin) | `MiniAppBumpVersionRequest { expectedParentRevId?, bump: "patch"\|"minor"\|"major", explicitVersion?, releaseNotes? }` | `201 JSON`: `MiniAppBumpVersionResponse { appId, previousVersion, newVersion, releaseNotes, revision }`（校验新版本不与已发布版本冲突且单调递增） |
| `POST /api/v1/fabushi/apps/{app_id}/repo/preflight` | `AuthBearer` (Owner/Admin) | `{ revId? }`（或 query `?rev_id=`） | `200 JSON`: `MiniAppRepoPreflightResponse { appId, revId, preflightReport: PreflightReportDto, upgradeDiff: Option<MiniAppDiffResponse> }` |
| `GET /api/v1/fabushi/apps/{app_id}/channels` | `OptionalAuth` | — | `200 JSON`: 当前 `stable` / `beta` 指针及已发布不可变版本列表 |
| `PUT /api/v1/fabushi/apps/{app_id}/channels` | `AuthBearer` (Owner/Admin) | `MiniAppChannelUpdateRequest { channel: "stable"\|"beta", version, reason? }` | `200 JSON`: `MiniAppChannelUpdateResponse { appId, channel, activeVersion, previousVersion, message }`（**瞬时零重审切换/回滚**：仅允许指向 `fapp_packages` 中已 `published` 且通过 `fapp_review_audits` 的版本；否则 `422` 拒绝） |
| `PUT /api/v1/fabushi/apps/{app_id}/repo/github` | `AuthBearer` (Owner/Admin) | `MiniAppGitHubLinkRequest { repositoryUrl?, allowRemix? }` | `200 JSON`: `MiniAppRepoInfoDto`（`repositoryUrl` 强制校验为公开 `https://` URL，禁止内网/凭据注入） |
| `POST /api/v1/fabushi/apps/{app_id}/fork` | `AuthBearer` | `MiniAppForkRequest { newSlug, newName?, description? }` | `201 JSON`: `MiniAppForkResponse { newAppId, newSlug, forkedFrom: AppForkSourceSpec, repo: MiniAppRepoInfoDto, headRevId }` |

### 4.2 存量 Catalog 与 Submission DTO 增量扩展（100% 向后兼容）

1. **`miniapp_package_contracts.rs`**：
   - 新增 `AppForkSourceSpec { app_id, version, author_name? }`；
   - `AppStoreListingSpec` 追加：`repository_url?: String`、`allow_remix: bool`、`forked_from?: AppForkSourceSpec`；
   - `AppCatalogItemDto` 追加：`active_channel?: String`、`beta_version?: String`、`repository_url?: String`、`allow_remix: bool`、`forked_from?: AppForkSourceSpec`、`release_notes?: String`；
   - `GET /api/v1/fabushi/apps/catalog` 与 `GET /api/v1/fabushi/apps/catalog/{app_id}` 支持 `?channel=stable|beta`（默认 `stable`），按 `miniapp_channel_pointers` 返回对应渠道活跃版本。
2. **`miniapp_submission_contracts.rs`**：
   - 新增 `UpgradeDiffSummaryDto { previous_version, changed_files, added_files, removed_files, added_capabilities, added_hosts, lines_added, lines_removed }`；
   - `SubmitStoreAppRequest` 追加：`source_rev_id?: String`、`channel?: String`（默认 `"stable"`，可选 `"beta"`）、`upgrade_diff_summary?: UpgradeDiffSummaryDto`；
   - `MyAppSubmissionItemDto` 追加：`active_stable_version?: String`、`active_beta_version?: String`、`head_rev_id?: String`、`repository_url?: String`、`allow_remix: bool`、`versions: Vec<String>`。
3. **乐观锁并发协议（`expectedParentRevId`）**：
   - `POST .../repo/commits`、`POST .../repo/revert`、`POST .../repo/bump-version` 全部在 SQLite `TransactionBehavior::Immediate` 事务内原子校验 `repo.head_rev_id == expected_parent_rev_id`；
   - 若多端并发编辑导致头指针已推进，事务立即回滚并返回 **`409 Conflict`**（附最新 `currentHeadRevId`），由端侧拉取 `/repo/diff` 合并或重试，彻底杜绝静默覆盖。

---

## 5. 五大安全不变式（Fail-Closed）

### 5.1 `.git/` 与构建/密钥产物双层排除门禁（`package.rs` + 验证期 + 云端提交）

在 `crates/fabushi_harness/src/apps/package.rs` 提供唯一公共判定函数 `pub fn is_excluded_package_entry(name: &str) -> bool`，由打包器（`collect_dir_files`）、云端修订树（`repo.rs`）、本地 Git 桥接（`repo_git.rs`）与 TypeScript SDK 共享同一策略：

- **强制排除清单（打包期静默跳过，验证期/提交期硬阻断）**：
  - VCS 目录与元数据：`.git`、`.hg`、`.svn`、`.staged`；
  - IDE/构建/依赖缓存：`.vscode`、`.idea`、`node_modules`、`target`、`__pycache__`；
  - OS 垃圾与嵌套归档：`.DS_Store`、`Thumbs.db`、`*.fapp`；
  - 符号链接与敏感密钥文件：所有 symlink 保持 Fail-Closed 拒绝；Stage-1 扫描对归档内异常走私的 `.git/*`、`.env*`、`*.pem`、`*.key`、`id_rsa`、`id_ed25519` 一律输出 Blocker 拦截，防止手工 ZIP 绕过打包器泄露私钥或完整 Git 历史。

### 5.2 已发布版本永久不可变性与零重审瞬时回滚

1. **不可变锁定**：`(app_id, version)` 一旦在 `fapp_packages` 处于 `status = 'published'`，其 `package_bytes`、`sha256`、`manifest_json` 与 `review_attestation_json` 永久不可修改（重复提交不同哈希一律返回 `409 Conflict`）；下载响应持续携带 `Cache-Control: public, max-age=31536000, immutable` 与 `X-Fabushi-Package-Sha256`。
2. **渠道回滚安全证明**：`PUT /api/v1/fabushi/apps/{app_id}/channels` 将 `stable` 从 `1.2.0` 切回 `1.1.0` 时，服务端原子验证：
   - `(app_id, "1.1.0")` 存在于 `fapp_packages` 且 `status == 'published'`（未被 `unpublished` 或 `quarantined`）；
   - 存在对应的有效 `fapp_review_audits` 通过记录（`decision == 'approve'` 且 `server_outcome == 'published'`）；
   - 操作者为 `owner_user_id` 或管理员。
   满足后直接原子更新 `miniapp_channel_pointers`，**零 AI Token、零二次人工/AI 审查、毫秒级生效**，且不删除或修改 `1.2.0` 历史归档。

### 5.3 Diff-Aware Official AI Review（全量 Stage-1 SAST + Diff 聚焦 Stage-2）

1. **Stage-1 永远 100% 全量执行**：无论首次上架还是小版本更新，`run_preflight_fapp` 始终对整个 `.fapp` 包执行完整 Zip-Slip/Zip-Bomb、SHA-256 完整性、Ed25519 验签、排除清单检查、Skill/Workflow/WASM 静态安全扫描；存在任意 Blocker 直接中止，零用户 Token 消耗。
2. **Stage-2 Diff 聚焦增量审查（`reviewer.rs`：`build_diff_aware_review_user_prompt` / `run_official_ai_review_with_diff`）**：
   - 在已有已发布基线版本时，将 `[PREFLIGHT_HOST_FACTS]` 中的权威 `UpgradeDiffSummary`（变更文件列表、`addedCapabilities`、`addedHosts`、`linesAdded`/`linesRemoved`）与随机 128-bit Nonce 围栏（`wrap_untrusted_data`）包裹的变更 Unified Diff + 完整 `manifest.json` 提交给隔离零工具评审轮次，显著降低微调更新的输入 Token 消耗。
   - **安全升级回退全量条件**：若 `requires_permission_approval == true`（新增能力/域名/信任降级）、变更触及 `skills/*`/`workflows/*`/`logic/*.wasm`、或变更比例超过阈值，自动提供全量关键源码摘录以防绕过。
   - **护栏零妥协**：完整复用 `OFFICIAL_REVIEW_SYSTEM_PROMPT`、`parse_and_enforce_verdict` 全部 6 维 Rust 硬阈值（`overall >= 75`、`securityMalware >= 80`、`privacyPermissions >= 75`、`contentLegalSafety >= 80`、`blockingIssues == []`）以及 Ed25519 签名证明（`verify_review_attestation`），保持既有 `run_official_local_ai_review` 签名 100% 兼容。

### 5.4 E2EE 开发者 Ed25519 签名密钥同步（复用 `UserVault`，零服务端明文，Fail-Closed）

1. **零新造加密协议，复用既有 `UserVault`**：
   - 在 `crates/fabushi_harness/src/apps/repo_vault.rs` 与 `crates/gpui_telegram_proto/src/user_vault.rs` 锁定统一 Vault 分类与键名：
     - `USER_VAULT_DEVELOPER_KEY_CATEGORY = "developer_keys"`（在服务端 `routes/user_vault.rs::validate_category` 白名单放行）
     - `USER_VAULT_DEVELOPER_KEY_NAME = "fabushi_miniapp_ed25519_v1"`
   - 严禁修改 `DEVICE_SYNC_CODE_DOMAIN_V1` 与既有 Split-Key V2 / Device Trust Ring X25519 协议。
2. **客户端 E2EE 载荷（`DeveloperKeyVaultPayloadDto` / `DeveloperSigningKeyVaultRecord`）**：
   ```json
   {
     "schemaVersion": 1,
     "keyId": "dev-ed25519-a1b2c3d4e5f60708",
     "publicKeyHex": "<64-hex>",
     "signingKeyHex": "<64-hex>",
     "createdAt": "2026-12-08T03:00:00Z"
   }
   ```
   - 由客户端使用已解锁的 `UserVault` 根密钥本地加密为 `(nonce_b64, ciphertext_b64)` 后同步至 `/api/v1/user-vault/items/developer_keys/fabushi_miniapp_ed25519_v1`，**服务端全程零明文可见**。
   - `import_developer_key_from_vault` 校验 `signingKeyHex` 派生的公钥与 `publicKeyHex`/`keyId` 完全一致后，通过 `DeveloperSigningKeyStore::import_signing_key` 持久化至原生 OS Keyring（`com.fabushi.developer-signing.<user_id>`）或严格 `0600` 密钥文件（iOS 存 Keychain、Android 存 Keystore、Extension 存已解锁会话 WebCrypto 内存），全程 `Zeroizing` 托管。
3. **Fail-Closed 与发布者公钥连续性**：
   - 若 OS Keyring/`0600` 文件不可用或 `UserVault` 未解锁，签名与发布操作直接失败返回结构化错误，**严禁退化为 `InMemoryKeyringProvider` 或静默生成新密钥**。
   - 应用首次发布后在 `miniapp_repos.pinned_publisher_pubkey_hex` 钉扎公钥，后续更新强制校验签名公钥一致，保护消费端 TOFU 密钥信任链。

### 5.5 消费端 Permission Diff Gate（升级与渠道回滚统一裁决）

所有端侧安装器（Desktop `FabushiAppInstaller`、Mobile `FabushiMobileAppCore`、CLI `fabushi app install`、Extension IndexedDB Installer）强制执行：
1. **发布者公钥连续性校验**：新版本签名公钥与当前已安装槽位公钥不匹配时直接拒绝安装。
2. **全量执行 `compute_permission_diff(installed_manifest, candidate_manifest)`**：
   - 包括正常升级（`1.0.0 -> 1.1.0`）与渠道回滚（`1.2.0 -> 1.1.0`，防止旧版本持有更宽权限或域名被静默恢复）；
   - `requiresUserApproval == false`（权限不变或收缩且信任等级未降级）：静默写入非活跃 A/B 槽并原子翻转；
   - `requiresUserApproval == true`（新增任意能力/域名/子域/localhost 或信任降级）：**暂停自动更新（Fail-Closed）**，弹出权限差分确认对话框，仅在用户显式授权（`approved_diff = true`）后切换槽位。

---

## 6. GitHub Sync、Actions 自动发布与社区 Remix/Fork 生态

### 6.1 GitHub 仓库绑定与安全推送

- **元数据绑定**：通过 `PUT /api/v1/fabushi/apps/{app_id}/repo/github` 关联 `repositoryUrl`（严格经 `browser_policy::network` 校验为公开 `https://` URL，禁止内网 IP/凭据/控制字符）及 `allowRemix` 开关，同步写入 `manifest.listing.repositoryUrl` 与 `miniapp_repos`。
- **本地真 Git 远端推送（Desktop / CLI）**：`repo_git::configure_and_push_github_remote` 校验 `https://github.com/...` URL 后配置 `origin` 并推送分支与 `v<semver>` Release Tag（带超时隔离、禁止强推）。

### 6.2 GitHub Actions 自动发布（`fabushi app publish`）

- **CLI 扩展子命令（`crates/gpui_telegram_cli`，严守 H5 零 Desktop 依赖）**：
  - `fabushi app repo <init|status|log|diff|commit|push|pull|revert>`
  - `fabushi app bump <patch|minor|major> [--notes "..."]`
  - `fabushi app channel <list|set|rollback> <app_id> --channel stable|beta --version <semver>`
  - `fabushi app fork <app_id> --slug <new_slug> [--name "..."]`
  - `fabushi app key <status|sync-vault|export-ci>`
  - `fabushi app publish <dir-or-fapp> --channel stable|beta --confirm-review-quota --non-interactive --json`
- **工作流模板（`repo_git::generate_github_publish_workflow` → `.github/workflows/fabushi-publish.yml`）**：
  - 监听 `push.tags: ["v*"]`，使用规范 `FABUSHI_*` 环境变量（`FABUSHI_SERVER_URL`、`FABUSHI_API_TOKEN`、`FABUSHI_DEV_SIGNING_KEY_HEX`、`FABUSHI_REVIEW_PROVIDER`、`FABUSHI_REVIEW_MODEL`、`FABUSHI_REVIEW_API_KEY`），先执行 `fabushi app preflight . --json`，通过后执行 `fabushi app publish . --confirm-review-quota --non-interactive --json`；私钥读入 `Zeroizing` 且绝不回显日志。

### 6.3 社区 Remix / Fork 机制（`allowRemix` & `forkedFrom`）

1. **清单元数据**：在 `manifest.listing`（`AppStoreListingSpec`）中以向后兼容字段声明：
   ```json
   "listing": {
     "repositoryUrl": "https://github.com/alice/dharma-timer",
     "allowRemix": true,
     "forkedFrom": {
       "appId": "community.alice.dharma-timer",
       "version": "1.2.0",
       "authorName": "Alice"
     }
   }
   ```
2. **Fork 隔离与安全清洗不变式**：
   - `POST /api/v1/fabushi/apps/{app_id}/fork` 校验源应用 `allow_remix == 1` 且处于 `published`（或调用者即源作者）；新 `newAppId` 禁止非管理员占用 `com.fabushi.*`。
   - 仅复制源修订树内容文件，**强制剥离**原 `signature.ed25519`、原 `reviewBadge`、商户凭据/`app_secret`、`vault.secrets`、原用户 `storage.sync` 数据。
   - 自动改写新 `manifest.json`（新 `id`/`slug`/`name`、`version = "0.1.0"`、`trustTier = "localDev"`、写入 `listing.forkedFrom`），以新作者身份创建独立 `miniapp_repos` 与根修订；上架商店必须以新作者 Ed25519 密钥独立通过 Stage-1 + Stage-2 审查。

---

## 7. 移动端 UniFFI 与 Chrome MV3 扩展对齐契约

### 7.1 Mobile UniFFI 新增契约（`sdk/mobile/uniffi/fabushi_app_core.udl` + `mobile_ffi.rs`）

`FabushiMobileAppCore` 新增 7 个纯 Rust、零 `git`、零 JIT 方法（同步映射至 `sdk/mobile/ios/` Swift 与 `sdk/mobile/android/` Kotlin 封装及 Studio 视图辅助组件）：

| UniFFI 方法签名 | 职责 |
|---|---|
| `install_preview_package(fapp_bytes: bytes) -> string` | 安装 `localDev` 草稿至隔离预览命名空间（不覆盖正式槽位），返回 `{ appId, slug, version, previewLaunchUrl, hasDeclarativeUi, hasWebUi }` |
| `build_and_sign_fapp_from_tree(files_json: string, signing_key_hex: string?, for_store: boolean) -> bytes` | 纯 Rust 确定性 `.fapp` 打包与可选 Ed25519 签名 |
| `compute_tree_diff_json(old_files_json: string, new_files_json: string) -> string` | 离线计算 `MiniAppUpgradeDiffReport`（文件 Diff + 权限 Diff + 建议发布说明） |
| `bump_manifest_version_json(manifest_json: string, bump_kind: string, release_notes: string?) -> string` | 离线升级 `manifest.json` SemVer（`patch`/`minor`/`major`）并更新 `listing.releaseNotes` |
| `run_preflight_fapp_json(fapp_bytes: bytes) -> string` | 端侧离线执行完整 Stage-1 确定性 SAST 与打包校验，返回 `PreflightReport` JSON |
| `generate_developer_signing_key_json() -> string` | OS CSPRNG 生成开发者 Ed25519 密钥对 JSON（供 Keychain/Keystore + E2EE `UserVault` 存储） |
| `derive_developer_public_key_json(signing_key_hex: string) -> string` | 从私钥种子派生 `keyId` 与 `publicKeyHex` 用于校验与展示 |

### 7.2 Chrome MV3 Extension (`fabushi-Extension` `v0.2.0` → `v0.3.0`)

- `browser-extension/src/shared/miniapp_repo_types.ts`：与 `miniapp_repo_contracts.rs` 1:1 对应的 `camelCase` TypeScript 类型。
- `browser-extension/src/shared/miniapp_preview_bundler.ts`：纯 TS 预览 HTML 打包器，安全内联同源相对 CSS/JS/SVG 资产并阻断 XSS 与路径穿越。
- `browser-extension/src/ui/api/server_api.ts`：补齐全部 `/api/v1/fabushi/apps/{app_id}/{repo,repo/revisions,repo/tree,repo/diff,repo/commits,repo/revert,repo/bump-version,repo/preflight,repo/preview.fapp,channels,repo/github,fork}` 强类型方法。
- `browser-extension/src/ui/components/MiniAppStudioPanel.tsx`（挂载至 `HermesStudio.tsx` 新增 `MiniApp Studio` 页签，含 zh-CN/en 双语 `translations.ts` 与 4 主题 `styles.css`）：提供 My MiniApps 与 Store 视图（含 Remix/Fork）、在线代码编辑器 + 乐观锁提交、修订时间轴 + 逐行 Diff + 权限差分提示 + 一键回退、SemVer Bump + Preflight + `stable`/`beta` 渠道瞬时回滚、GitHub 绑定 + Actions YAML 一键复制及“Continue with Bot”协作跳转。
- `browser-extension/src/ui/components/MiniAppHost.tsx`：新增 `previewFiles` / `previewRevId` 实时沙盒热预览模式（`sandbox="allow-scripts"` iframe + `PREVIEW · rev` 徽标与刷新按钮）。

---

## 8. 验证矩阵与双仓发布检查清单（`v2.22.0` + `v0.3.0`）

### 8.1 自动化测试与安全验收矩阵

| 验证域 | 必过用例 |
|---|---|
| **Proto 与序列化** | `gpui_telegram_proto` 全部新增 DTO `camelCase` 双向往返测试，以及旧版 `AppStoreListingSpec` / `AppCatalogItemDto` / `SubmitStoreAppRequest` JSON 缺省新字段 100% 兼容反序列化。 |
| **打包排除与安全阻断** | 含 `.git/config`、`.DS_Store`、`node_modules/`、`target/`、`__pycache__/` 的目录经 `FappPackageBuilder::add_directory` 自动剥离；手工塞入 `.git/` 或敏感密钥的恶意 `.fapp` 在验证与预检阶段必被 Fail-Closed 拦截。 |
| **云端修订树与并发锁** | Migration **v61** 幂等执行 → 创建仓库与连续提交（Blob 去重命中）→ 过期 `expectedParentRevId` 必返 `409 Conflict` → `/repo/diff` 输出精准 Unified Diff 与 `requiresPermissionApproval` → `/repo/revert` 非破坏性生成新 `head` → `/repo/preview.fapp` 返回可验证 `localDev` 包。 |
| **本地真 Git 联动** | `init_miniapp_git_repo` → `create_git_checkpoint` → `revert_git_to_checkpoint`（保留历史）→ `tag_git_release` → `unpack_tree_to_workspace` 路径越界被 `verify_within_root` 阻断；无 `git` 环境优雅降级。 |
| **渠道回滚与不可变性** | 发布 `1.0.0`、`1.1.0` → 尝试覆写 `1.1.0` 不同字节必返 `409 Conflict` → `PUT /channels` 将 `stable` 切回 `1.0.0` 毫秒级成功且零 AI Review 调用 → 指向未审核/已隔离版本必返 `422`；消费端升级/回滚触发 Permission Diff Gate。 |
| **Diff-Aware Review** | `run_official_ai_review_with_diff` 复用全量 Stage-1 与隔离 Stage-2、产出精简 Diff 提示并严格执行 6 维 Rust 后置阈值与 Ed25519 签名验证。 |
| **E2EE 密钥同步** | `export_developer_key_for_vault` → `UserVault` (`developer_keys` / `fabushi_miniapp_ed25519_v1`) 密文同步（服务端零明文）→ `import_developer_key_from_vault` 跨端恢复一致公钥与 `keyId`；密钥库不可用时 Fail-Closed 报错（零 `InMemoryKeyringProvider`）。 |
| **Mobile UniFFI & CLI & Extension** | UniFFI 7 个新方法通过单测且 `mobile_ffi.rs` ≤ 800 行、零 `git` 依赖；CLI `fabushi app repo/bump/channel/fork/key/publish` 全绿且零 Desktop 依赖；`fabushi-Extension` `npm run typecheck`、`npm run build`、`npm run package` 及预览打包器 XSS/路径穿越单测全绿。 |

### 8.2 三大门禁与双仓发布检查清单

- [ ] **串行构建与垃圾回收**：使用仓库唯一 `target/`（`CARGO_BUILD_JOBS=4`，无 `mold` 环境传 `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS=""`），每次 `cargo` 运行后立即执行 `python3 scripts/clean_build_garbage.py`。
- [ ] **门禁 1**：`python3 scripts/check_opencode_guardrails.py` 6/6 PASS（R1–R6 全绿）。
- [ ] **门禁 2**：`python3 scripts/check_fabushi_harness_guardrails.py` 7/7 PASS（所有 `fabushi_harness/src/**/*.rs` ≤ 800 行、零死代码压制、H3/H5 全绿）。
- [ ] **门禁 3**：`python3 scripts/verify_ledger_closure.py --ci-without-upstream --skip-cargo`（Gates 1–6.6 与红线 1–3 零破坏）。
- [ ] **文档 Append-Only**：仅在 `TEST_INFRA.md` 与 `TEST_READY.md` 末尾追加 `v2.22.0` / `v0.3.0` 验证记录。
- [ ] **主仓发布（`bhrumom/gpui-fabushi` `v2.21.0` → `v2.22.0`）**：升级根 `Cargo.toml` 版本、通过全部受影响 crate 测试与门禁后提交推送并打 Tag `v2.22.0`。
- [ ] **扩展仓发布（`fabushi-extension/fabushi-Extension` `v0.2.0` → `v0.3.0`）**：同步升级 `browser-extension/package.json` 与 `browser-extension/public/manifest.json` 版本至 `0.3.0`，验证构建/打包/单测全绿并运行 `clean_build_garbage.py` 后提交推送并打 Tag `v0.3.0`。
