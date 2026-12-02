# Coding Images

Coding Images 是一组基于 NixOS runtime 的开发容器，支持 `linux/amd64` 和
`linux/arm64`。共享开发工具由 Nix profile 提供；Rust 工具链和 Rust CLI
使用仓库级版本锁。Podman engine 单独运行，通过 Compose Unix socket 供开发镜像使用。

## 镜像结构

```mermaid
flowchart TD
    Base["nixos-dockers/base"] --> Common["common"]
    Common --> Podman["podman"]
    Common --> NpinsCommon["npins-common"]
    Podman --> Rust["rust-common"]
    Podman --> Qemu["qemu-common"]
    Rust --> NpinsRust["npins-rust"]
    Rust --> Wasm["rust-wasm"]
    Rust --> Cross["rust-cross"]
    Qemu --> QemuRust["qemu-rust-common"]
    QemuRust --> QemuCross["qemu-rust-cross"]
    PodmanEngine["nixos-dockers/podman"] -. "Compose socket" .-> Podman
    PodmanEngine -. "Compose socket" .-> Qemu
```

只有 `common` 直接继承 `ghcr.io/shaogme/nixos-dockers/base`。其余镜像沿图中的
runtime DAG 继承。上游 base 提供 Nix、`container-init`、`dev-env`、基础 shell
和非 root 用户；Coding Images 各层按需添加工具。

## 工具和配置

`common` 通过 Nix profile 安装 Python、Node.js、pnpm、Yarn、Git、GitHub CLI、
`jq`、ripgrep、`bubblewrap`、`rsync`、`direnv` 和 `nix-direnv` 等共享工具。
`images/npins/**` 在对应镜像层通过 Nix profile 安装 npins。

Rust 系列工具由 [tooling/rust-tools.toml](tooling/rust-tools.toml) 声明期望版本、
工具命令、Rust components、targets 和镜像 profile；[tooling/rust-tools.lock.json](tooling/rust-tools.lock.json)
是 manager 生成的完整解析结果，包含固定 artifact URL 与 SHA-256。镜像通过独立
`rust-tool` manager 安装并验证 Rust stable/nightly、Rustup CLI 和预编译工具。manager
不会运行 `cargo-binstall`，也不会回退到源码编译。QEMU、debugger、Zig 等普通系统工具
仍由对应镜像的 Nix profile 提供。

`.github/workflows/update-lock.yml` 定期或手动按 config 更新 lock，并创建 pull request
供 review。镜像构建和 Docker 集成测试会在 amd64、arm64 上验证已锁定的命令和 toolchains。
manager 的 crate 检查与 lock 离线校验见 [tooling/README.md](tooling/README.md)。

所有镜像继续使用 `/etc/dev-env/profiles.d` 下的受信任 TOML profile，并通过
`extends` 合并 common、Podman、Rust、WASM、QEMU 等环境。Bootstrap profile 负责目录、
身份和软链接；environment profile 负责环境变量、PATH 和运行时 inputs。

镜像不会安装 Codex、Claude Code、OpenCode、Antigravity CLI 或 Devbox。使用这些工具时，
请在自己的派生镜像或容器中安装。镜像仍会创建并链接
`/data/coding-config/{claude,codex,gemini,opencode}`，以便 `coding-config` volume
保存配置和凭证；这些目录不代表对应 CLI 已安装。

## 数据卷

Compose 和 Dev Container 配置保留以下共享路径：

| Volume | 容器路径 | 用途 |
| --- | --- | --- |
| `coding-config` | `/data/coding-config` | AI 工具配置与凭证 |
| `cargo` | `/data/cargo` | `CARGO_HOME`、registry、Git checkout |
| `rust-target` | `/data/.cargo/target` | Rust 构建产物 |
| `cache` | `/data/cache` | sccache 和其他可复用缓存 |
| `qemu-data` | `/data/qemu` | QEMU 虚拟机数据 |
| `podman-socket` | `/run/podman` | Podman client 到 engine 的 Unix socket |
| `podman-data` | `/var/lib/containers` | 独立 Podman engine 的容器存储 |

不同镜像只挂载所需 volume。升级 Compose 文件后旧的 `devbox-data` volume 不再被引用；
仓库不会删除或清理用户的 Docker/Podman volume。

## 使用

开发 common 镜像：

```bash
docker run --rm -it \
  -v "$PWD:/workspace" \
  -v coding-config:/data/coding-config \
  ghcr.io/shaogme/coding-images/common:latest
```

使用 Rust 和 Podman 的项目可从仓库根目录启动对应 Compose 配置：

```bash
docker compose -f images/rust/cross/docker-compose.yml up -d
docker compose -f images/rust/cross/docker-compose.yml exec dev dev shell
```

各镜像的 Compose 配置还包含与其功能对应的 Cargo、缓存、QEMU 和 Podman 卷及设备。

基于 common 派生自己的工具镜像：

```dockerfile
FROM ghcr.io/shaogme/coding-images/common:latest
RUN nix profile add nixpkgs#your-tool
```

若从 `nixos-dockers/base` 开始构建，派生镜像需自行添加 common 工具和所需的
`dev-env.toml` profile。

## 本地构建

`scripts/build_local.sh` 会先准备基础镜像，再按 runtime DAG 使用本地架构 tag 传递父镜像，
暂存 Rust manager、config 和 lock，然后只构建 runtime 镜像。这样每个父镜像只需准备一次，
不会在每个派生层重复从 GHCR 拉取；输出同时带有 `local/coding-images/<name>:<arch>` 和配置的
`REPO_PREFIX/<name>:latest` tag：

```bash
./scripts/build_local.sh common
./scripts/build_local.sh rust-common
./scripts/build_local.sh rust-wasm
./scripts/build_local.sh rust-cross
./scripts/build_local.sh all
```

默认从 GHCR 拉取 `nixos-dockers/base:latest`。使用本地 NixOS base 时设置：

```bash
BASE_PARENT_IMAGE_OVERRIDE=local/nixos-dockers/base:latest ./scripts/build_local.sh common
```

`NIXOS_DOCKERS_VERSION` 可选择 GHCR 的 base/podman 上游 tag。`REPO_PREFIX` 可改变
Coding Images 本地输出 tag 前缀。

## CI 与验证

GitHub Actions 根据 runtime DAG 构建并发布 amd64/arm64 镜像。`push=false` 时，父 runtime
通过校验过的临时 archive 传递。Rust manager workspace 门禁和 config/lock 离线校验在构建流程中运行。

常用镜像集成测试：

```bash
cargo fmt --manifest-path tooling/rust-tool/Cargo.toml --all -- --check
cargo clippy --manifest-path tooling/rust-tool/Cargo.toml --workspace --all-targets -- -D warnings
cargo test --manifest-path tooling/rust-tool/Cargo.toml --workspace --locked
cargo run --manifest-path tooling/rust-tool/Cargo.toml --locked -p rust-tool-cli -- \
  --config tooling/rust-tools.toml --lock tooling/rust-tools.lock.json lock check
./images/common/tests/docker.sh
./images/rust/common/tests/docker.sh
./images/rust/wasm/tests/docker.sh
./images/rust/cross/tests/docker.sh
./images/podman/tests/docker.sh
./images/qemu/common/tests/docker.sh
./images/qemu/rust/common/tests/docker.sh
./images/qemu/rust/cross/tests/docker.sh
```

`nixos-dockers` 自身的 workspace、base 和 Podman VM 测试见
[nixos-dockers/README.md](nixos-dockers/README.md)。

## 项目结构

```text
images/                 # common、Podman、npins、Rust 和 QEMU runtime 镜像
tooling/                # Rust manager workspace、config、lock 和维护说明
scripts/                # 镜像 DAG 发现、本地构建和 Rust tooling staging
.github/workflows/      # 多架构构建、发布和 Docker 集成测试
nixos-dockers/          # NixOS base/Podman runtime、container-init 和 dev-env
```
