# Rust 工具管理器

`rust-tool` 是仓库内的 Rust 工具与 Rust toolchain 管理 CLI。它读取人工维护的
[`../rust-tools.toml`](../rust-tools.toml) 和生成的
[`../rust-tools.lock.json`](../rust-tools.lock.json)，解析上游发布并安装锁文件记录的
预编译工具。本文描述当前代码与配置的行为；锁文件格式当前为 schema v4，配置格式为
schema v2。

## 工作区结构

工作区根目录是 `tooling/rust-tool/`，CLI 包名为 `rust-tool-cli`，生成的二进制名为
`rust-tool`。工作区使用 Rust 2024 Edition，最低 Rust 版本为 1.90。

| crate | 职责 |
| --- | --- |
| `rust-tool-model` | 工具、命令、profile、toolchain、target triple、归档路径和摘要等领域类型。 |
| `rust-tool-config` | 读取 TOML 配置，校验 schema、provider、profile、命令映射和 target。 |
| `rust-tool-lock` | 读取、校验、序列化 JSON 锁文件；写入时用同目录临时文件和原子替换。 |
| `rust-tool-binstall` | 解析 Cargo crate 归档中的 `package.metadata.binstall`，并生成预编译包候选。这里实现的是元数据和候选解析，不会调用 `cargo-binstall`。 |
| `rust-tool-rust-dist` | 解析 Rust 官方 distribution manifest，按 host、component 和 Rust target 生成组件计划。 |
| `rust-tool-net` | HTTPS 请求、下载、超时、重试、响应大小限制和并发限制。 |
| `rust-tool-resolver` | 查询 crates.io、GitHub 和 Rust distribution，解析版本及归档，并生成或更新锁文件。 |
| `rust-tool-installer` | 下载并校验归档、提取可执行文件、安装 Rustup toolchains、发布 profile 并检查已安装内容。 |
| `rust-tool-cli` | `rust-tool` 命令行入口和子命令编排。 |

## 当前配置

配置文件是 `tooling/rust-tools.toml`。TOML 采用严格字段校验，未知字段会报错。主要字段
如下：

| 字段 | 用途 |
| --- | --- |
| `schema-version` | 当前必须为 `2`。 |
| `binstall-metadata-version` | rust-tool 解析 crate 的 binstall metadata 时用于求值版本条件的稳定 semver；当前仓库配置为 `1.30.0`。它不代表 rust-tool 会启动或委托给该版本的 `cargo-binstall`。 |
| `download-concurrency` | 网络解析并发数，范围为 1 到 64，省略时为 10。 |
| `supported-hosts` | 可安装环境的完整 host triple。当前配置为 x86_64 和 aarch64 GNU/Linux。schema v2 仅支持 Linux，且要求同时声明这两种架构。 |
| `[toolchains.<id>]` | 声明 `stable` 或 `nightly` channel，以及 `clippy`、`miri`、`rust-src`、`rustfmt` 等扩展组件。当前配置只在 nightly 声明 Miri。 |
| `[profiles.<id>]` | 声明该 profile 安装哪些 toolchain，以及为这些 toolchain 安装哪些 Rust targets。 |
| `[tools.<id>]` | 声明工具 provider、版本策略、命令名、所属 profile、可用 artifact targets 和版本探针。 |

工具的 `version` 当前接受 `latest-stable` 或精确 semver。`kind` 支持：

* `github-release`：从指定 GitHub 仓库解析稳定 release 和对应平台归档。
* `cargo-prebuilt`：从 crates.io 读取 crate 版本及 `.crate` 元数据，再按声明顺序尝试
  `crate-metadata`、`quick-install` 等预编译来源。配置中的 `allow-source-build` 即使设为
  `true` 也会被拒绝；找不到可用预编译包时更新失败。
* `rustup-dist`：解析 Rustup 发布的 `rustup-init` bootstrap。此 provider 当前只接受 ID
  `rustup`、仓库 `rust-lang/rustup` 和 `latest-stable`。

配置 schema v2 必须包含 `binstall-metadata-version`。rust-tool 用该值解释 crate
`Cargo.toml` 中的 `package.metadata.binstall.overrides`，不会从环境变量、网络或已安装的
`cargo-binstall` 推断它。升级旧配置时，将 `schema-version` 改为 `2` 并填写一个完整、无
prerelease 或 build metadata 的 semver；缺少该字段的配置会被拒绝。该值参与规范化配置和
锁文件 `configDigest`。

crate metadata override 支持 target triple 和 `cfg(...)` selector。目标条件包括
`target_os`、`target_arch`、`target_env`、`target_vendor` 和 `target_family`；版本条件支持
`binstall_version_at_least = "M.m"` 或 `binstall_version_at_least = "M.m.p"`。两段版本按
patch 为 `0` 解释，条件在配置的 `binstall-metadata-version` 大于或等于门槛时匹配。版本
条件可与 target 条件组合在 `all(...)`、`any(...)` 和 `not(...)` 中，例如：

```toml
[package.metadata.binstall.overrides.'cfg(all(target_os = "linux", binstall_version_at_least = "1.30"))']
pkg-url = "https://example.invalid/releases/{target}.tar.xz"
pkg-fmt = "txz"
```

rust-tool 只实现上述 binstall metadata selector 子集。未知 key、无法解析的版本门槛和其他
cfg predicate 会带 selector 报错，不会被忽略或按默认匹配。

工具的 `targets` 是归档编译时使用的 artifact triple。Linux 工具可用 `artifact-libc`
覆盖 host 的 libc，例如在 GNU/Linux host 上选 musl 归档。配置校验会要求每个受支持 host
都能映射到该工具明确声明的 artifact target；安装时不会临时猜测或回退到其他 target。

`version-probe.argv` 和 `version-probe.parser` 指定 `verify` 如何查询工具版本。当前 parser
是 `semver-token`。探针可以直接调用声明的命令，也可以调用该命令对应的 Cargo 子命令；
例如 `cargo-edit` 用 `cargo upgrade --version` 检查包版本。

下面是当前配置中 `cargo-expand` 的条目示例。它固定版本，并为两个支持的 host 声明 GNU
artifact；实际配置还包括其他工具、profile 和 toolchain：

```toml
[tools.cargo-expand]
kind = "cargo-prebuilt"
crate = "cargo-expand"
version = "1.0.128"
commands = ["cargo-expand"]
profiles = ["rust-common", "qemu-rust-common"]
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"]
strategies = ["crate-metadata", "quick-install"]

[tools.cargo-expand.version-probe]
argv = ["cargo-expand", "--version"]
parser = "semver-token"
```

特殊包布局可以用 `binstall` 子表覆盖，例如 `wasmi_cli` 按版本、架构和 libc 拼出
GitHub Release URL，并指定归档内 binary 目录：

```toml
[tools.wasmi_cli.binstall]
pkg-url = "https://github.com/wasmi-labs/wasmi/releases/download/v{version}/wasmi-v{version}-{target-arch}-{target-libc}-full.tar.xz"
pkg-fmt = "txz"
bin-dir = "wasmi-v{version}-{target-arch}-{target-libc}-full/{bin}"
```

### 当前 toolchains 与 profiles

配置声明 `stable` 和 `nightly`，两个 toolchain 都包含 `clippy`、`rust-src`、`rustfmt`；
nightly 额外包含 `miri`。所有 profile 都安装这两个 toolchain。只有 `rust-wasm` 声明
`wasm32-unknown-unknown`，因此该 Rust target 不会由其他 profile 安装。

| profile | 普通工具命令 | Rust target |
| --- | --- | --- |
| `rust-common`、`qemu-rust-common` | `cargo-binstall`、`sccache`、`cargo-deny`、`cargo-nextest`、`cargo-add`、`cargo-rm`、`cargo-upgrade`、`cargo-sweep`、`cargo-geiger`、`cargo-audit`、`flamegraph`、`samply`、`cargo-asm`、`cargo-expand`、`cargo-bloat`、`rustup` | 无 |
| `rust-wasm` | `cargo-binstall`、`wasm-pack`、`wasm-bindgen`、`wasm-bindgen-test-runner`、`wasmi`、`rustup` | `wasm32-unknown-unknown` |
| `rust-cross`、`qemu-rust-cross` | `cargo-binstall`、`cross`、`cargo-zigbuild`、`rustup` | 无 |

表中的命令名是安装后的入口名。比如 `cargo-show-asm` crate 提供 `cargo-asm`；
`cargo-edit` 提供三个命令；`wasm-bindgen-cli` 提供两个命令。Rustup proxies 还会根据
profile 中的 components 创建 `cargo`、`rustc`、`rustdoc`、`cargo-clippy`、
`clippy-driver`、`rustfmt`、`cargo-fmt` 和 `cargo-miri` 等入口。

## 配置与锁文件的关系

`tooling/rust-tools.toml` 表达工具集合、版本跟踪方式、命令映射和平台策略；
`tooling/rust-tools.lock.json` 保存一次解析后的具体结果。锁文件包括：

* schema 版本、生成时间、host triple 列表，以及规范化配置内容的 SHA-256 digest。
* 每个工具的精确版本、provider 元数据和按 artifact triple 区分的归档 URL、SHA-256、
  格式、解析来源及归档内二进制路径。
* Cargo crate 的 registry checksum；GitHub 工具的仓库和 release tag 等来源信息。
* stable/nightly 的 channel 与不可变 manifest URL、manifest SHA-256、compiler version，
  以及 host components 和额外 Rust targets 的归档 URL 与 SHA-256。

管理器在读取配置和锁文件后会验证二者一致。配置语义改变后，旧锁文件的
`configDigest` 不再匹配，需要更新锁文件。注释和纯排版变化不进入规范化 TOML digest。
锁文件中的摘要必须是 64 位小写十六进制 SHA-256；重复 JSON map key、未知字段、缺失或
多余的工具、host、component 和 artifact 也会被拒绝。

## 命令

全局参数 `--config` 和 `--lock` 可指定文件路径。默认值相对于当前工作目录：

```text
--config tooling/rust-tools.toml
--lock   tooling/rust-tools.lock.json
```

### `validate` 与 `lock check`

二者都会本地读取并校验配置和锁文件，不访问上游：

```bash
rust-tool validate
rust-tool lock check
```

`validate` 还会输出配置与锁文件有效的确认信息；当前二者都要求提供一份完整、匹配的锁
文件。

### `lock update`

在线解析上游并更新锁文件。完整更新会解析全部工具和 Rust toolchains：

```bash
rust-tool lock update
```

常用选项：

```text
--tool <ID>                 只重新解析一个工具
--artifact-target <TRIPLE>  只重新解析该 artifact triple 对应的工具归档
--check                     执行相同的在线解析与摘要校验，但不写文件；锁文件过期时返回错误
```

部分更新要求现有锁文件已与配置匹配，并保留未选择的工具记录。指定 `--tool` 而不指定
target 时会重算该工具的全部 targets；只指定 target 时会更新配置中提供该 target 的工具。
如果部分更新会造成同一工具在平台间版本不一致，更新会失败并要求完整更新。部分更新
仍会重新解析所有 toolchains，所以它不是只访问单个上游 URL 的离线操作。

`lock update --check` 与 `lock check` 的区别是：前者会上网重新解析预期结果并比较锁文
件；后者只校验当前两个本地文件。更新器可使用 `GITHUB_TOKEN`，其次使用 `GH_TOKEN`，以
减少 GitHub API 限流。并发数来自配置中的 `download-concurrency`。

### `install`

按 profile 和 host 安装工具。省略 host 时，CLI 检测本机 host；当前配置实际只接受
`x86_64-unknown-linux-gnu` 和 `aarch64-unknown-linux-gnu`：

```bash
rust-tool install \
  --profile rust-wasm \
  --host x86_64-unknown-linux-gnu \
  --prefix /usr/local \
  --rustup-home /data/rustup
```

`--prefix` 默认是 `/usr/local`，`--rustup-home` 默认是 `/data/rustup`。自定义
`--rustup-home` 必须是绝对路径，不能是 `/`，也不能与 `--prefix` 重叠。安装会读取匹配的
配置和锁文件，下载工具归档并校验 SHA-256，再提取锁定路径中的可执行文件。Rustup
bootstrap 也从锁文件指定的 artifact 安装。安装操作需要网络；当前没有离线安装开关。

普通工具的归档提取到以 profile release 管理的目录；命令入口由 `/usr/local/bin` 下的
符号链接指向该 profile 的 `current/bin`。默认目录结构大致如下：

```text
/usr/local/opt/rust-tools/profiles/<profile>/<host>/
  current -> releases/<release-id>
  releases/<release-id>/bin/<command>
  releases/<release-id>/store/tools/<tool>/<version>/<artifact-target>/...
/usr/local/bin/<command> -> .../profiles/<profile>/<host>/current/bin/<command>
/data/rustup/
```

新 release 先在 staging 目录准备并验证，再发布 `current` 和命令链接。`rustup-home` 也先
在其目标文件系统内的临时目录构建，发布时事务性替换 Rustup home 的目录项，不改名
Rustup home 目录本身，因此可将该目录用作独立挂载点。失败时会恢复旧目录项。
多个 profile 使用同一个 `--rustup-home` 时，后一次安装会以该 profile 的 toolchains 和
targets 替换之前的 Rustup home 内容。

安装的 Rust 命令使用 Rustup 原生 proxies，toolchain 默认设为 stable。Rustup 自动安装与
自动更新均关闭，缺失的 override 不会在使用时从分发源补装。可用
`cargo +nightly`、`rustup run nightly ...`、`RUSTUP_TOOLCHAIN` 或 Rustup override 选择
nightly。Miri 只配置在 nightly；`cargo miri` 在默认 stable 下不可用，应使用
`cargo +nightly miri`。入口是 Rustup 提供的 `cargo-miri` proxy，没有单独的 `miri` alias。

用户 Cargo 包目录和 Rustup toolchains 分开：镜像将 `RUSTUP_HOME` 指向 `/data/rustup`，
通常将持久化 `CARGO_HOME` 指向 `/data/cargo`。安装 bootstrap 时管理器使用临时 Cargo
home，并把 rustup 可执行文件复制到 profile release。

### `verify`

按 profile 校验已安装状态，不负责安装：

```bash
rust-tool verify --profile rust-wasm --host x86_64-unknown-linux-gnu
```

校验包括命令是否存在且可执行、版本探针是否匹配锁定 semver、Rustup 是否列出所需
toolchain/components/targets，以及已安装 Rust manifest/compiler version 和 target
library directory 是否符合预期。它读取锁文件和本地安装内容，不会重新解析上游 release。

### `list`

列出锁文件中的工具版本、命令和 toolchain 版本；可用 profile 过滤：

```bash
rust-tool list
rust-tool list --profile rust-common
```

该命令同样要求本地配置与锁文件通过校验。

## 解析和安装细节

* GitHub Release 工具按 release 资产解析。Cargo 预编译工具先读取 `.crate` 并校验 crates.io
  checksum，再解析 crate 的 binstall metadata、GitHub Release 默认资产布局或
  cargo-quickinstall。自定义 `binstall.pkg-url`、`pkg-fmt`、`bin-dir` 用于当前项目中需要
  覆盖的发布布局，例如 `wasmi_cli`。
* 更新阶段会下载候选归档、计算 SHA-256 并检查其中声明的命令路径；安装阶段再下载锁定
  URL，并在提取前校验 lock 中的 SHA-256。安装后 `verify` 会检查命令及版本探针。解析
  `.crate` 只为读取元数据和校验 checksum，不会运行 crate 中的 build script。install 不会
  调用 `cargo install`，也不会让 `cargo-binstall` 作为安装引擎。
* 支持 `raw`、`tar.gz`、`tar.xz`/`txz` 和 zip 归档。raw 只能提供一个命令；zip 只支持
  stored/deflate。归档路径会拒绝绝对路径、`..`、符号链接和特殊文件，提取器也限制条目
  数量、单文件大小和总展开大小。
* Rust distribution parser 按官方 manifest 中的 package/component/target 关系解析，不
  根据文件名猜组件。缺少所需 host component 或 Rust target 时，更新锁文件会失败。
* HTTP 层默认使用 30 秒请求超时、最多 3 次指数退避重试、10 路并发和下载大小上限；
  `download-concurrency` 调整解析器并发度。

## 构建与仓库集成

本地用 Cargo 构建 CLI：

```bash
cargo build --manifest-path tooling/rust-tool/Cargo.toml --locked \
  -p rust-tool-cli --release
```

运行工作区中的 CLI：

```bash
cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked \
  -p rust-tool-cli -- --config tooling/rust-tools.toml \
  --lock tooling/rust-tools.lock.json lock check
```

镜像构建使用 `tooling/rust-tool/rust-tool.nix` 通过 Nix 构建静态 manager；
[`scripts/stage_rust_tooling.sh`](../../scripts/stage_rust_tooling.sh) 把二进制、配置和锁文
件放进 Docker context 的 `.build-tooling/`，并先运行 `lock check`。Rust Dockerfile 随后按
对应 profile 执行 `install` 和 `verify`。

更新工具版本或组件时，修改 `tooling/rust-tools.toml` 后运行：

```bash
cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked \
  -p rust-tool-cli -- lock update
cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked \
  -p rust-tool-cli -- lock check
```

工作区 CI 还会运行 `cargo fmt --check`、Clippy、workspace tests 和 `lock check`。锁更新
workflow 定期运行 resolver tests、在线刷新锁文件并创建更新 PR。

## 当前实现限制与注意事项

1. 当前仓库配置面向 x86_64/aarch64 GNU/Linux 镜像；配置 schema v2 不支持其他 OS 或架构。个别
   CLI 工具会明确选择 musl artifact，但安装 host 仍是 GNU/Linux。
2. 所有 Cargo 工具只安装预编译 artifact。当前策略不是通用 Cargo 包管理器，也不负责普通
   Rust 项目依赖、开发者个人 toolchain 或系统工具。
3. Rustup toolchain 使用 lock 中的不可变 manifest 和各组件归档 URL/SHA-256。安装器先下载
   并校验这些内容，再为单次安装构造仅暴露锁定归档候选的本地 distribution mirror，并通过
   `RUSTUP_DIST_SERVER=file://...` 调用 `rustup toolchain install`。安装后会比较 Rustup
   sysroot manifest 与锁定 manifest 的语义内容；lock v4 不再保存可变 channel manifest。
