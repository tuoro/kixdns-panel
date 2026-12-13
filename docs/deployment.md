# KixDNS Panel 部署指南

**简体中文** | [English](deployment.en.md)

## 支持范围

- 带 systemd 的 Linux x86_64/ARM64
- GLIBC 2.35 及以上：Ubuntu 22.04、Debian 12 或更新发行版
- 需要 `systemctl`、`sha256sum`、`getent`；一键安装和下载示例另需 `curl`、`jq`、`unzip`
- OpenWrt（procd，没有 systemd）见下面的[「OpenWrt / procd」](#openwrt--procd没有-systemd)：不依赖 GLIBC，正式 Release 带 musl 静态链接的 OpenWrt 安装包 `kixdns-panel-openwrt-<架构>.tar.gz`
- Docker（amd64、arm64）见下面的[「Docker」](#docker)：镜像 `ghcr.io/tuoro/kixdns-panel`

以下是 systemd 发行版的安装方式；OpenWrt 和 Docker 直接看[「OpenWrt / procd」](#openwrt--procd没有-systemd)、[「Docker」](#docker)那两节。

完整安装包在面板的 [GitHub Releases](https://github.com/tuoro/kixdns-panel/releases) 发布，包含 KixDNS Enhanced、Panel Server、前端静态资源、服务单元和安装脚本。

## 安装

### 一键安装

读取最新正式 Release，按架构选包，校验 GitHub 提供的 SHA-256 后调用包内安装器：

```bash
curl -fsSL https://raw.githubusercontent.com/tuoro/kixdns-panel/main/scripts/one-click-install.sh | sudo bash
```

固定版本：

```bash
curl -fsSL https://raw.githubusercontent.com/tuoro/kixdns-panel/main/scripts/one-click-install.sh \
  | sudo bash -s -- --version v4.6.0
```

- [安装参数](#安装参数)同样写在 `| sudo bash -s --` 之后
- 已装同一版本且面板在运行时，读完 Release 信息就结束，不下载安装包；加 `--reinstall` 强制修复性重装。面板没在运行时自动按修复性重装处理
- 读取 Release 用的是 GitHub API，匿名每个出口 IP 每小时 60 次。提示 HTTP 403/429 时稍后重试，或写入只读 Token 后重跑（安装时会交给面板账号，之后「系统」页也能用）：

  ```bash
  sudo install -d -m 0755 /var/lib/kixdns-panel
  read -rsp 'GitHub Token: ' token && printf '%s\n' "$token" \
    | sudo install -m 0600 /dev/stdin /var/lib/kixdns-panel/github-token; unset token
  ```

  也可以改用下面的手动安装，Release 下载不经过 API。

### 手动安装

```bash
# ARM64 把 x86_64 换成 arm64
curl -fL -o kixdns-panel.zip \
  https://github.com/tuoro/kixdns-panel/releases/download/v4.6.0/kixdns-panel-linux-x86_64.zip
mkdir kixdns-panel && unzip kixdns-panel.zip -d kixdns-panel
cd kixdns-panel
sudo bash ./scripts/install.sh
```

安装脚本会校验包内 `SHA256SUMS`。首次安装不会自动启动 KixDNS。

所有需要你决定的问题（迁移已有 KixDNS、关闭 systemd-resolved 的 53 端口监听）都在改动主机之前问完。之后的安装要么全部完成，要么全部回滚：中途失败、按 Ctrl-C、SSH 断线都会恢复原有程序和服务，这次新建的账号和目录也一起删掉。服务启动后安装器会等面板稳定运行并接受连接（迁移或升级时重启过的 KixDNS 也要保持运行），否则同样回滚，并给出查看日志的命令。

### 安装参数

| 参数 | 用途 |
| --- | --- |
| `--replace-existing` | 同意把已有的 KixDNS 迁移为增强版；无人值守安装遇到已有 KixDNS 时必需 |
| `--reinstall` | 已安装同一版本时仍重新安装，用来修复被改动或损坏的安装 |
| `--panel-only-update` | 只更新面板，等同「系统」页的面板更新；不替换 KixDNS。只有要交还旧版交给面板的配置目录时（见下文），才改 unit 里的配置路径、按原状态重启一次 KixDNS |
| `--kixdns-unit`、`--kixdns-config`、`--kixdns-binary`、`--control-socket` | 已有 KixDNS 不在默认位置、又无法从 unit 自动检测时手动指定 |

全新安装时，`--kixdns-config` 决定配置放在哪里。面板要能写配置所在的目录，所以这个目录要么还不存在（由安装器新建），要么是默认的 `/etc/kixdns/`（里面只放着这份配置时；还放着别的文件就同样拒绝），要么是上次安装用过、卸载时保留了面板配置的那个；落在别的已有目录里的路径（如 `/etc/foo.json`）会在改动主机之前被拒绝。安装器这样新建的目录卸载时不删，配置留在里面。所有路径参数都不能含 `.`、`..` 或空的一段（`//`）。

更早的版本允许把配置放进 `/etc` 这样已有的公共目录，那个目录就归了面板。这样的主机升级时（包括「系统」页的在线更新），配置挪到 `/etc/kixdns/pipeline.json`，原来的目录交还 root（`root:root 0755`），安装结果会列出来；`/etc/kixdns/pipeline.json` 已经有文件，或者 `/etc/kixdns/` 里还放着别的文件时，安装器在改动主机之前停下。只放着这份配置的目录照旧。

一键安装把参数放在 `bash -s --` 之后；运行安装器前会先检查，拼错的参数不会改动主机：

```bash
curl -fsSL https://raw.githubusercontent.com/tuoro/kixdns-panel/main/scripts/one-click-install.sh \
  | sudo bash -s -- --replace-existing
```

### 重复运行与升级

- 已安装的面板与安装包是同一版本（正式包比较 Release 标签，开发构建比较构建提交）且面板在运行时，安装器只提示「已安装，未作任何修改」并退出；要修复安装就加 `--reinstall`。面板没在运行时安装器会说明原因，并自动按 `--reinstall` 重新安装
- 覆盖安装或升级只在 KixDNS 程序或 unit 确实变化时才停止并按原状态重启它，否则 DNS 不中断；会停止时安装器会先说明
- 结果第一行是装好的版本，随后是面板地址和 KixDNS 的实际状态，构建提交在最后一行

### 开发构建

`main` 分支的 Action 包只用于验证和开发，通过 nightly.link 匿名下载。下面的示例额外核对 GitHub 记录的 Artifact digest：

```bash
REPOSITORY=tuoro/kixdns-panel
WORKFLOW=build-panel.yml
ARTIFACT=kixdns-panel-linux-x86_64   # 或 kixdns-panel-linux-arm64

# 只取本仓库自己 push 触发的运行：fork 发来的 PR 也可能出现在 branch=main 的结果里
RUN_ID="$(curl -fsSL \
  "https://api.github.com/repos/${REPOSITORY}/actions/workflows/${WORKFLOW}/runs?branch=main&status=success&event=push&per_page=20" \
  | jq -r --arg repo "$REPOSITORY" '[.workflow_runs[] | select(.head_repository.full_name == $repo)][0].id')"
DIGEST="$(curl -fsSL \
  "https://api.github.com/repos/${REPOSITORY}/actions/runs/${RUN_ID}/artifacts?per_page=100" \
  | jq -r --arg name "$ARTIFACT" '.artifacts[] | select(.name == $name and .expired == false) | .digest')"

curl -fL -o kixdns-panel.zip \
  "https://nightly.link/${REPOSITORY}/workflows/${WORKFLOW}/main/${ARTIFACT}.zip"
printf '%s  %s\n' "${DIGEST#sha256:}" kixdns-panel.zip | sha256sum --check -
```

开发构建不会触发面板的更新提示。

### 主机上已有 KixDNS

安装器发现不是本面板安装的 KixDNS 时，会列出检测到的 unit、配置、程序和运行状态，说明迁移会做什么，再问「迁移为增强版？[y/N]」。默认不迁移，回答 `n` 或直接回车会取消安装，主机不作任何修改。

迁移会：

- 把原配置一字不差地复制到 `/etc/kixdns-panel/kixdns/pipeline.json`（路径写入 `panel.env`），面板只改这份副本。原配置文件和它所在的目录不动，属主和权限也不改；面板能写的只有副本所在的目录和 `/var/lib/kixdns-panel`
- 用增强版替换 KixDNS 程序和 systemd unit
- 把原 unit（连同它的 drop-in，不管放在哪）与运行、开机状态备份到 `/var/lib/kixdns-panel-backup/external-backup/`，这个目录只有 root 能进。卸载恢复成功后这份备份就删掉，以后再迁移按那时主机上的 KixDNS 重新备份。旧版把备份放在面板能写的 `/var/lib/kixdns-panel/external-backup/`。这一版的安装器或卸载器在一台主机上第一次运行时，先停下面板和它账号的所有进程，在原地查它是不是 root 建的（目录和每个文件都归 root、不是符号链接、没有别的硬链接），是才挪过来（不在同一个文件系统就复制过来、查过再换上、再删原来的）；不是的挪进只有 root 能进的 `/var/lib/kixdns-panel-backup/quarantine/`（不在同一个文件系统就直接删掉），这次和以后都不再用（挪进去的整个改归 root），说一声，当作没有这份备份接着做；记录里有符号链接的一律挪走、不接手（v4.3.4 用 `systemctl link` 装的原 unit 就备份成了符号链接），这时原来的 unit 不会自动恢复，提示里写了怎么手动装回；只有 root 能进的那里已经有一份时，用那份，旧位置的照样挪走。第一次运行以后（旧位置原来有没有备份都一样）在 `/var/lib/kixdns-panel-backup/.adopted` 留下标记：之后旧位置再出现的东西一律不验、不用，直接挪走，因为「归 root」证明不了是 root 建的（保留 KixDNS、删除面板数据时，root 自己也会把面板的文件交给 root）。挪过来以后不再放回旧位置，所以新版的安装器和卸载器要一起用：旧版的卸载器看不到新位置的备份
- 保持原来的运行状态：运行中的迁移后继续运行，已停止的保持停止；增强版起不来时整个安装回滚到迁移前，副本和它的目录一并删掉
- 卸载面板时选择移除增强版，放回原 unit 并恢复原来的运行状态。原来的 KixDNS 用回迁移前的配置，副本随增强版删除；在面板里改过的配置不会带回去，需要的话卸载前先备份副本

迁移后的 KixDNS 以 `kixdns` 账号运行。原配置里写的文件（GeoSite、GeoIP、DoH 证书等）这个账号读不到，或者放在服务看不到的 `/home`、`/root`、`/run/user`、`/tmp`、`/var/tmp` 里时，安装器在改动主机之前拒绝迁移，列出每个文件和原因。调整权限或把文件移到别处、改好原配置后重新运行即可。面板自己（`kixdns-panel` 账号）也读原配置里的 GeoSite、GeoIP 文件，用来挑 GeoSite 分类、给 IP 标地区；它读不到时迁移照常进行，DNS 不受影响，安装结果会列出这些文件，放宽权限后刷新面板页面即可。原配置里的相对路径按 KixDNS 的工作目录 `/` 解析，原 unit 设了 `WorkingDirectory=` 的，先改成绝对路径。

v4.3.4 及更早的安装器迁移时直接接管原配置：原位置不变，所在目录改归面板，面板就能写那整个目录（配置放在 `/etc` 时就是整个 `/etc`）。这样的主机升级时（包括「系统」页的在线更新）改成上面的副本方式：把当时的配置复制成副本，`panel.env` 和 unit 改指副本，KixDNS 按原来的状态重启一次。原配置留着升级时的内容，和它所在的目录一起交还给原来的 KixDNS。旧版没有记下它们原来的属主和权限，安装器按备份的原 unit（备份里没有时按名字在 systemd 的搜索路径上找，drop-in 也算）定：目录 `root:root 0755`；文件归 root，组是原 unit 运行用的组，`0640`；原 unit 以 root 运行时 `root:root 0600`，看不出来（比如 `DynamicUser=yes`）时 `0644`。已经不归面板的目录（比如管理员自己改回了 root）照原样留着。安装结果只列出真改了的路径和改之前的样子。以后卸载恢复时，原来的 KixDNS 用的是升级那时面板保存的配置，卸载器会说明；没升级就直接卸载的，恢复时同样交还；保留 KixDNS 和面板配置卸载时，原配置所在的目录也交还 `root:root 0755`，配置文件留给接着运行的 KixDNS，以后重装升级时再交还。

无人值守安装（没有终端，或经 `curl | sudo bash`）必须加 `--replace-existing` 才会迁移，否则直接退出并给出命令。

上次卸载时选了保留 KixDNS，留下的是面板自带的增强版（它跑的是 `/var/lib/kixdns-panel/bin/kixdns`）：重装时直接接着管它，不用 `--replace-existing`，也不问。它本来就是面板装的，不另做备份，以后卸载时选择移除会把它删掉；迁移来的主机上迁移前的备份还在时，照旧能恢复原来的 KixDNS。

早期版本的「仅安装面板」模式已经移除：它装出的面板无法启动。`--keep-existing` 会被拒绝；装过这种模式的主机请先运行 `sudo kixdns-panel-uninstall`（原来的 KixDNS 保持不变），再重新安装并选择迁移。卸载时保留了配置也可以直接重新安装，残留的旧设置会被清掉。

### 端口 53

KixDNS 默认监听 `0.0.0.0:53`。安装器在改动主机之前按配置里的 `bind_udp`/`bind_tcp` 检查端口：

- **被 systemd-resolved 占用**（Ubuntu 默认的 `127.0.0.53`）：有终端时询问是否关闭它的本机监听，默认不关。同意后安装器写入 `/etc/systemd/resolved.conf.d/kixdns-panel.conf`（`DNSStubListener=no`），在 `/etc/resolv.conf` 指向本机缓存时把它改指向 `/run/systemd/resolve/resolv.conf`，重启 systemd-resolved，并确认端口已空出、本机域名解析仍正常；任何一步失败都会回滚。原来的 `resolv.conf` 记录在只有 root 能进的 `/var/lib/kixdns-panel-backup/resolved-stub/`，卸载时选择移除 KixDNS 会恢复原样（保留 KixDNS 时只给出恢复命令，因为它还在用这个端口）
- **不同意或无人值守**：什么都不改，安装结果里给出手动执行的命令
- **被其他程序占用**：报告进程名和 PID，从不动它；这次安装若要重启一个原本在运行的 KixDNS，会在改动主机之前停下

### OpenWrt / procd（没有 systemd）

OpenWrt 有单独的安装包，面板、服务助手和内核都是 musl 静态链接的，支持 OpenWrt 24.10 和 25.12、x86_64 和 arm64。在路由器上执行：

```sh
uclient-fetch -qO- https://raw.githubusercontent.com/tuoro/kixdns-panel/main/deploy/openwrt/one-click-install.sh | sh
```

装完打开 `http://<路由器 LAN 地址>:5738`。在面板「系统」页点「启动」，内核就接管 53 端口：dnsmasq 的 DNS 挪到 5353，DHCP 照常，`.lan` 主机名转给 dnsmasq；点「停止」原样还回去。面板和内核都在「系统」页在线更新。

**路由器上要开着智能流控**：比 v4.3.7 新的安装包装好就开着；用 v4.3.7 及更早版本装的是关的，升级也不会改，要在「配置 → 基础设置 → 智能流控」打开，保存后重启一次 KixDNS。不开的话有设备猛发查询、上游又回得慢时，内核可能因为内存不足被系统杀掉。

**只回答本地网络的查询默认开着**：安装包里的默认配置把 `local_clients_only` 打开，路由器上的内核只应答本机和局域网的查询；从旧版本升级上来的保留原来的配置，不会自动打开。安装包默认听 `[::]:53`，公网 IPv6 地址也一并服务，不打开的话公网上的扫描能拿它当开放解析器。局域网以外还有客户端要问它时，到「配置 → 基础设置 → 基础与监听」关掉这一项，保存后重载就生效，不用重启。

和 systemd 版不同的地方：面板默认只听 LAN 口的地址，查询日志默认放内存，进程以 root 运行。启用 DNS、更新、卸载和常用设置见 [`deploy/openwrt/README.md`](../deploy/openwrt/README.md)，实现细节和自己编译打包见 [`deploy/openwrt/DEVELOPMENT.md`](../deploy/openwrt/DEVELOPMENT.md)。

### Docker

镜像是 [`ghcr.io/tuoro/kixdns-panel`](https://github.com/tuoro/kixdns-panel/pkgs/container/kixdns-panel)，amd64 和 arm64，随每个正式版发布，标签有 `latest`、主次版本（如 `4.6`）和完整版本（如 `4.6.0`）。面板和内核在一个容器里，只映射一个数据目录 `/data`：配置、数据库、在线装的内核和面板都在里面。下面把它放在主机的 `/opt/kixdns-panel/data`，两种启动方式任选一种。

**用 docker run**：

```bash
docker run -d --name kixdns-panel \
  --restart unless-stopped \
  --network host \
  -e TZ=Asia/Shanghai \
  -v /opt/kixdns-panel/data:/data \
  ghcr.io/tuoro/kixdns-panel:latest
```

**用 Docker Compose**：和上面那条等价。新建 `/opt/kixdns-panel/compose.yaml`：

```yaml
services:
  kixdns-panel:
    image: ghcr.io/tuoro/kixdns-panel:latest
    container_name: kixdns-panel
    restart: unless-stopped
    network_mode: host
    environment:
      TZ: Asia/Shanghai
    volumes:
      - ./data:/data
```

在这个目录里启动，`./data` 就是 `/opt/kixdns-panel/data`：

```bash
cd /opt/kixdns-panel
docker compose up -d
```

启动以后打开 `http://<主机地址>:5738` 创建管理员。KixDNS 随容器启动，默认配置听 `0.0.0.0:53`、转给 `1.1.1.1`；和 systemd 版的全新安装一样，面板第一次启动时导入一次镜像自带的 GeoSite。在「系统」页停止以后，重启、重建容器都还停着，点「启动」才再起来。

**从现有安装搬过来**：第一次启动之前把原来的 `pipeline.json` 放到 `/opt/kixdns-panel/data/config/pipeline.json`，面板首次启动时把它导入成第一个版本（文件会改给容器里的面板用户，内容不动）。面板的账号和版本历史不跟着搬；自带的 GeoSite 不自动导入（原来的配置可能有意不用它），要用就在「Geo 数据」里点「导入」。

**主机的 53 端口被 systemd-resolved 占着**（Ubuntu 默认，它听 `127.0.0.53:53`）：host 网络下内核听不上 `0.0.0.0:53`，「系统」页显示启动失败，运行日志里是 `Address in use`。关掉它的本机监听，再到「系统」页启动：

```bash
sudo mkdir -p /etc/systemd/resolved.conf.d
printf '[Resolve]\nDNSStubListener=no\n' | sudo tee /etc/systemd/resolved.conf.d/kixdns.conf
sudo ln -sf /run/systemd/resolve/resolv.conf /etc/resolv.conf
sudo systemctl restart systemd-resolved
```

不想动 systemd-resolved 的，在「配置 → 基础设置」把监听地址改成主机的局域网地址（如 `192.168.1.20:53`），它和 `127.0.0.53` 不冲突；保存以后再到「系统」页启动。

**网络**：推荐 host 网络，内核才看得到真实的客户端 IP，按客户端分流、查询日志和智能流控才按设备算。面板默认听所有网卡的 `5738`，**不要把它暴露到公网**；只给本机反向代理用时设 `KIXDNS_PANEL_BIND=127.0.0.1:5738`。桥接网络也能用：把 `--network host` 换成 `-p 53:53/udp -p 53:53/tcp -p 5738:5738`（compose 里去掉 `network_mode: host`，在 `ports` 下写同样的三条）。这样可能看不到真实的客户端 IP，取决于 Docker 的网络设置（Docker Desktop、rootless、userland-proxy 时都是网关的地址）；映射主机的 53 一样会碰上 systemd-resolved，处理同上，或者只映射到局域网地址（`192.168.1.20:53:53/udp`）。

**面板的运行参数**用 `docker run` 的 `-e` 设（compose 写在 `environment` 下），名字和 systemd 版 `panel.env` 的一样：

| 变量 | 默认 | 用途 |
| --- | --- | --- |
| `KIXDNS_PANEL_BIND` | `0.0.0.0:5738` | 面板的监听地址 |
| `KIXDNS_PANEL_SECURE_COOKIE` | `false` | 在 HTTPS 反向代理后面时设成 `true` |
| `KIXDNS_TRUSTED_PROXIES` | 空 | 可以提供 `X-Forwarded-For` 的反向代理 CIDR |
| `KIXDNS_GITHUB_TOKEN_FILE` | `/data/config/github-token` | GitHub Token 文件（容器里的路径）；在「系统」页填的也存在这里 |
| `KIXDNS_QUERYLOG_DIR` | `/data/logs/querylog` | 查询日志目录；要放内存就挂一个 tmpfs 指过去：`--tmpfs /querylog -e KIXDNS_QUERYLOG_DIR=/querylog` |
| `RUST_LOG` | 面板 `info`，内核 `info,kixdns::engine::phases=warn` | 日志级别，设了面板和内核都用 |
| `TZ` | UTC | 时区 |

别的路径都由容器的布局定，设了也不算。

**数据目录**（容器里的路径，在主机上就是 `/opt/kixdns-panel/data` 下面）：

| 路径 | 内容 |
| --- | --- |
| `/data/config/` | `pipeline.json`（内核配置）、`panel.db`（账号、版本历史、审计）、`github-token`。**要备份的就是这个目录** |
| `/data/geo/` | GeoIP/GeoSite 数据和拦截列表 |
| `/data/kernels/` | 正在用的内核 `kixdns` 和本机的版本库存 `versions/` |
| `/data/panel/` | 在线装的面板（每个版本一个目录）和在线更新的状态 |
| `/data/logs/` | 内核日志 `kixdns.log`（超过 8 MiB 滚到 `.1`）、查询日志 `querylog/` |
| `/data/supervisor/` | 容器主进程的记录：内核是不是被停了，哪些在线装的面板起不来 |

**更新**：

- 面板：在「系统」页点「在线更新」。面板下载这一版的 OpenWrt 安装包（同一批 musl 程序），核对 SHA-256，把面板、网页和 GeoSite 装进 `/data/panel/<版本>/` 再换上；内核一直跑着，DNS 不断。新版起来以后 60 秒内连着退出 3 次，就退回上一份，「系统」页说为什么。也可以换新镜像：`docker pull ghcr.io/tuoro/kixdns-panel:latest`，再 `docker rm -f kixdns-panel`，用同一条 `docker run` 重建（compose 是 `docker compose pull && docker compose up -d`），数据都在；镜像里的和在线装的哪个新就跑哪个，一样新时接着跑在线装的那份
- 内核：和 systemd 版一样在「系统」页更新、回退。拉了带更新内核的镜像时，面板启动后自动换成镜像带的那个（同样先查配置兼容、失败换回，记进操作审计）；在线装上的更新的内核不会被换成旧的

**日志和排查**：`docker logs kixdns-panel` 是容器主进程和面板的输出，内核的起停、面板换版本、退回的原因都在这里；内核自己的日志在「日志」页，也在 `/opt/kixdns-panel/data/logs/kixdns.log`。`docker ps` 里的健康状态：面板答得上、内核没有连着崩到不再拉起，就是 healthy；自己停了内核不算不健康。

**忘记管理员密码**：

```bash
docker exec -u kixdns-panel kixdns-panel /opt/kixdns-panel/bin/kixdns-panel-server --database /data/config/panel.db reset-admin
```

在线更新过面板的，把 `/opt/kixdns-panel/bin` 换成 `/data/panel/<版本>/bin`（版本见「系统」页）。

**权限**：容器的主进程（服务助手的看管模式 `kixdns-panel-helper supervise`）以 root 运行，只管起停；内核以 `kixdns`（5533）运行，只带 `CAP_NET_BIND_SERVICE`，描述符上限 65536；面板以 `kixdns-panel`（5738）运行；两者共用组 5533，和 systemd 版一样。root 从不执行 `/data` 里的文件。

**卸载**：`docker rm -f kixdns-panel`（compose 是 `docker compose down`），数据还在 `/opt/kixdns-panel/data`；连数据一起删就再删掉这个目录。

## 首次访问

默认监听 `0.0.0.0:5738`。安装器会用默认路由对应的内网 IPv4 生成访问链接，如 `http://192.168.1.20:5738`；多网卡时地址不通可用 `ip -4 address` 找其他地址。首次访问创建管理员，密码至少 12 个字符。

`0.0.0.0` 包括公网网卡：**不要在路由器上映射 `5738`**，防火墙或安全组只放行可信网段。只需本机反向代理时，把 `/etc/kixdns-panel/panel.env` 的 `KIXDNS_PANEL_BIND` 改为 `127.0.0.1:5738` 并重启面板。升级不会改动这个设置。

### 忘记管理员密码

面板里没有找回密码的入口，在面板所在的机器上执行：

```bash
sudo -u kixdns-panel /usr/local/bin/kixdns-panel-server --database /var/lib/kixdns-panel/panel.db reset-admin
```

它删除所有管理员账号和登录会话，配置、版本历史和操作审计都保留，操作审计里会多一条「重置管理员」。之后打开面板会重新进入「创建管理员」。重置后尽快打开面板创建新的管理员：在那之前，能访问面板的人都能抢先创建。改过 `KIXDNS_PANEL_DATABASE` 的，把 `--database` 换成 `/etc/kixdns-panel/panel.env` 里的路径。

## HTTPS 反向代理

Nginx 最小片段（TLS 按现有配置补充）：

```nginx
location / {
    proxy_pass http://127.0.0.1:5738;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    proxy_set_header X-Forwarded-Proto https;
    proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
}
```

启用 HTTPS 后打开 Secure Cookie：

```bash
sudo sed -i 's/^KIXDNS_PANEL_SECURE_COOKIE=.*/KIXDNS_PANEL_SECURE_COOKIE=true/' \
  /etc/kixdns-panel/panel.env
sudo systemctl restart kixdns-panel.service
```

面板默认不信任任何代理传来的 `X-Forwarded-For`：没有反向代理时，别人自己写的这个头不能绕过登录限流。放在反向代理后面时，要把代理的地址写进 `KIXDNS_TRUSTED_PROXIES`，否则登录限流会把所有人算在代理一个地址上，几次输错就锁住所有经代理登录的人。代理就在本机时：

```bash
sudo sed -i 's|^KIXDNS_TRUSTED_PROXIES=.*|KIXDNS_TRUSTED_PROXIES=127.0.0.1/32,::1/128|' /etc/kixdns-panel/panel.env
sudo grep -q '^KIXDNS_TRUSTED_PROXIES=' /etc/kixdns-panel/panel.env || \
  echo 'KIXDNS_TRUSTED_PROXIES=127.0.0.1/32,::1/128' | sudo tee -a /etc/kixdns-panel/panel.env
sudo systemctl restart kixdns-panel.service
```

代理在容器或其他主机上时，写它的精确 CIDR。没写对、又在反向代理后面的，面板会在运行日志里提醒一次。

v4.3.4 及更早的示例默认信任本机代理，从那时装起的主机，`panel.env` 里还写着 `127.0.0.1/32,::1/128`。升级不改这个值：改成谁都不信以后，本机 Nginx 后面的人几次输错就全被锁住。安装器只把它上面那行说明换成新的，并在安装结果里提醒一次。这台主机上没有反向代理时，把它清空更安全：

```bash
sudo sed -i 's|^KIXDNS_TRUSTED_PROXIES=.*|KIXDNS_TRUSTED_PROXIES=|' /etc/kixdns-panel/panel.env
sudo systemctl restart kixdns-panel.service
```

## 权限模型

两个不可登录的系统账号：

| 账号 | 权限 |
| --- | --- |
| `kixdns` | 运行 DNS 数据面；只读配置；通过 `CAP_NET_BIND_SERVICE` 监听 53 端口 |
| `kixdns-panel` | 写配置、SQLite 与受管 KixDNS 二进制；读管理 Socket 与 journal |

面板进程不以 root 运行。启停 KixDNS 和面板自更新经由 root 运行的 `kixdns-panel-helper` 完成：它只监听权限 `0600` 的 Unix Socket 并用 `SO_PEERCRED` 核对调用方 UID，只接受 `start`、`stop`、`restart` 和固定的 `panel-update`，不执行 Shell、不接受 URL 或路径。

**root 做事的规则**：安装器、卸载器把 `kixdns-panel` 账号当作攻击者：它不能变成 root，也不能左右 root 做什么。root 碰到面板能写的路径、读面板能影响的数据时都照下面四条（`scripts/install.sh` 和 `scripts/uninstall.sh` 开头写着同样的四条）：

1. 迁移前的备份、关掉 systemd-resolved 监听时的记录，和 `/var/lib/kixdns-panel-backup/` 里的一切，每读一次都先验：这个目录和它上面每一层都归 root、不是符号链接，目录是 `0700`；记录里只有归 root 的普通文件，每个只有一个链接。验不过的挪进 `/var/lib/kixdns-panel-backup/quarantine/`（名字带时间；不在同一个文件系统就直接删掉），这次和以后都不再用，并说清是哪一份、为什么、接下来怎么办。旧版放在面板状态目录里的记录只接手一次，之后那里再有的都不用（见上面「迁移」）
2. 面板账号还有进程时，root 不碰它能写的路径：先停 `kixdns-panel-helper`（面板能请它以 root 起在线更新），再停面板，再以它的身份 `kill -KILL -1`，一直到一个都不剩；这些路径上的事全做完（安装失败的回滚也一样）才重新启动 helper 和面板。安装器、卸载器和在线更新同一时间只跑一个（锁在只有 root 能进的 `/run/kixdns-panel-root/` 里，锁文件是 root 的 0600，每次打开都查过；以面板账号这类别的身份运行的子进程，开始之前先关掉 2 以上的文件描述符，锁不会经它们落到面板手里；整个运行都拿着；锁在别人手里时说出拿着它的进程）。在线更新走同一条路
3. 面板能写的路径上不跟着符号链接走：`chown -h`；`chmod` 只用在停了面板以后查过不是符号链接的目录和普通文件上；已有的、面板能写的目录不用 `install -d`
4. `panel.env` 只有它和上面每一层目录都归 root、别人写不进时才信；不然 KixDNS 配置的路径照 root 才能改的 KixDNS unit 认，对不上安装器就停下，卸载器就当作 KixDNS 不归面板管：KixDNS、它的 unit 用着的配置（哪怕在 `/etc/kixdns-panel` 里）和 kixdns 账号都留着；它记的账号和归属一律不认；重写时照安装包的示例写，只照原来的保留面板这个进程自己的几项（监听地址、Secure Cookie、可信代理、日志级别、诊断服务器），每一项照格式严格验过，验不过的换成示例的值并说明；别的一项也不带过来（原来那份挪进 quarantine，不在同一个文件系统时复制一份，都只有 root 能读）。在线更新时这段说明也接在系统页上的更新结果后面。写进 `panel.env` 的每一项都照格式验过（提交、编号、来源、路径、unit 名）

**日志页的权限边界**：日志页需要 `kixdns-panel` 属于 `systemd-journal` 组，而 journald 不支持按 unit 授权，所以该组能读宿主机全部 journal。不接受的话，把 `kixdns-panel` 移出该组并停用日志页；不要改用带通配符的 sudoers 规则，那会扩大命令执行范围。

## 关键路径

| 路径 | 用途 |
| --- | --- |
| `/etc/kixdns/pipeline.json` | 全新安装的 KixDNS 配置，面板原子写入 |
| `/etc/kixdns-panel/kixdns/pipeline.json` | 迁移来的主机上的 KixDNS 配置：原配置的副本，面板原子写入 |
| `/etc/kixdns-panel/panel.env` | 面板启动参数 |
| `/var/lib/kixdns-panel/panel.db` | 用户、会话、配置历史、审计、版本记录与请求量采样 |
| `/var/lib/kixdns-panel/bin/kixdns` | 受管 KixDNS 二进制 |
| `/var/lib/kixdns-panel/versions/` | 已下载的 KixDNS 版本 |
| `/var/lib/kixdns-panel/bundle/` | 安装包自带 KixDNS 的构建身份 |
| `/var/lib/kixdns-panel/geo/` | 按内容摘要保存的 GeoIP/GeoSite 数据 |
| `/var/lib/kixdns-panel/querylog/` | 查询日志（目录 `0700`、文件 `0600`）：每小时一段，写的时候就压成 `.jsonl.zst`；旧版留下的 `.jsonl.gz` 照样能读 |
| `/var/lib/kixdns-panel/github-token` | 可选 GitHub Token（`0600`） |
| `/var/lib/kixdns-panel-update/` | 在线更新状态，root 写、面板只读 |
| `/var/lib/kixdns-panel-backup/` | 迁移前的备份和关掉 systemd-resolved 本机监听时的记录，只有 root 能进（`0700`） |
| `/run/kixdns/admin.sock` | 增强控制通道（`0660`） |
| `/run/kixdns-panel/control.sock` | helper 通道（`0600`） |
| `/usr/local/libexec/kixdns-panel-helper` | root helper |
| `/usr/share/kixdns-panel/web` | 前端静态资源 |
| `/usr/share/kixdns-panel/geo` | 安装包自带的 GeoSite：`geosite.dat`、来源说明 `geosite.json` 和它的 GPL-3.0 许可证，面板升级时整体替换 |

数据库有界：配置历史最多 100 条，审计事件最多 10,000 条，请求量采样每 60 秒一个、只留 25 小时，都在写入时顺带清理。查询日志也有界：按保留时间（默认 90 天）和空间上限（默认 500 MB，按磁盘上实际占的、压缩后的大小算）删最早的那一段，两样都在查询日志的设置里改。

## 服务启停

- 只有启动、停止、重启三个动作；没有「重载」
- **启动**同时启用开机自启，**停止**同时禁用，**重启**不改变开机策略——宿主机重启后保持你最后的选择
- 首次安装为停止且未启用；迁移、覆盖升级和「系统」页更新或回退内核都保留原有启停与开机状态
- KixDNS 停止后，概览和查询排行继续显示最后一次数据并标明已停止更新

配置保存不重启服务，而是走 KixDNS 的文件监听热加载：写入前由 KixDNS 校验，写入后必须等到新的 `reload_sequence` 且摘要一致，否则面板恢复旧配置。

## KixDNS 内核更新

内核来自 fork [tuoro/kixdns](https://github.com/tuoro/kixdns) 的正式发布，版本是日期 `YYYY.MM.DD`，同一天再发布是 `YYYY.MM.DD.N`。「系统」页只看最新的一个，只有更新的日期版本才提示「有新版本」；依赖修复也会发新版本，不另外提示。「发布说明」链到这一版的发布页。

更新内核时，面板：

1. 只接受页面上看到的那个内核包编号，重新读一次最新发布；这期间又发布了新版本就返回 `409`，刷新后再更新。不接受前端给的 URL 或路径
2. 先用发布清单里的配置能力预检当前配置，不兼容就返回 `422 unsupported_config_fields`，不下载、不停服务、不改配置
3. 从发布页下载本机架构的包，核对清单里的 SHA-256 和大小、包内 `SHA256SUMS`、来源说明（仓库、版本、提交、原版提交、架构、控制协议）、配置能力、ELF 格式与 CPU 架构
4. 激活时再次校验并替换二进制，保持服务原来的启停状态：运行中的服务重启一次并等待健康检查，失败则换回原版本再重启；已停止的服务不会被启动，新版本在下次启动时生效。切换从不改变开机自启
5. 切换在独立的后台任务里执行，浏览器中途断开不会让它停在半路

本机只留当前内核和上一个。「当前安装」底部的「回退」换回上一个内核，不用联网；换回之后原来的内核成了上一个，再回退一次就换回来。更早的内核不保留，需要时安装对应的旧面板版本（见上文固定版本安装）。

还在用旧内核的主机：面板仓库按补丁集构建的 Action 内核（p28 及更早）和更早的 Release 内核都已停止更新。新面板启动后在后台把它换成 fork 的最新版本，走和「更新」同一套校验与回滚。任何一步失败都保持原样、记进操作审计，下次启动面板时再试，也可以在「系统」页手动更新。换下之后自己回退到旧内核的，面板不再替换。

v3.4.0 及更早的面板已经没有新内核可装：面板仓库不再构建 p28，已装的内核照常运行。升级面板以后，新面板会按上面的方式把内核换成 fork 的最新版本。

新配置字段的兼容规则见[配置能力契约](config-capabilities.md)。

## GeoIP 与 GeoSite 数据

配置页支持两种模式：

- **远程链接**：只接受 HTTPS 直链。面板下载后按 SHA-256 存入 `/var/lib/kixdns-panel/geo/`，把本地路径写进配置；链接本身只存在面板数据库。单文件上限 128 MiB，GeoSite 最多 8 个。拒绝指向本机、私网和保留地址的链接，每次重定向都重新检查。定时更新、删除历史版本以后和面板启动时，自动删除当前清单和所有保留配置版本都不再引用的旧文件，回滚到任一保留版本时文件都还在。定时更新存的版本只保留最近 5 个，不占自己保存的版本那 100 个的名额，不会把自己保存的版本挤出历史，也不会因为天天更新攒下几十份旧数据
- **本地路径**：直接使用已有文件，不迁移、不覆盖

完整安装包自带一份打包时最新的 [Loyalsoldier](https://github.com/Loyalsoldier/v2ray-rules-dat) `geosite.dat`（GPL-3.0）。打包前核对发布页摘要、它自带的 `sha256sum` 文件和下载内容，并确认带着模板用到的 `cn`、`geolocation-!cn`、`category-ads-all` 分类。

- **全新安装**：面板首次启动导入一次，配置写上它的路径；KixDNS 还没启动时先存成待应用版本，启动后生效
- **升级和迁移**：不改配置。还没有任何 GeoSite 时，「Geo 数据」里出现「geosite.dat · 安装包自带 · 导入」，自己点；导入只填草稿，保存后生效
- **已经有 GeoSite**（链接、下载过的文件或配置里的路径）：既不提示也不导入，服务端同样拒绝。面板升级只替换 `/usr/share/kixdns-panel/geo` 里那份，不碰已导入的文件和配置
- 导入后来源记为 Loyalsoldier 的 `latest` 下载链接；「自动更新」默认关闭，选每天或每周后按这个链接更新，也可以换成自己的链接

## 面板更新

「系统」页可在线更新到 `tuoro/kixdns-panel` 最新正式 Release；命令行的等价做法是用新版本的包运行 `install.sh --panel-only-update`。也可以下载完整包直接重新运行 `install.sh` 升级，KixDNS 只在程序或 unit 变化时按原状态重启。

- 只更新 Panel Server、前端、helper、安装与卸载脚本和面板 unit；**KixDNS 二进制、配置和启停状态都不动**。新面板启动时可能把 `panel.db` 升级到新结构
- 浏览器不能指定 URL、路径或版本；下载后先校验 GitHub 资产摘要，再校验包内 `SHA256SUMS`
- 失败自动恢复旧面板和更新前的 `panel.db`（连同 `-wal`、`-shm`），并确认旧面板重新稳定运行；旧面板仍起不来时安装器会明说，并给出 `journalctl -u kixdns-panel.service -n 50 --no-pager`
- 更新期间面板短暂重启，页面重连后自动刷新
- 失败时系统页显示具体原因（安装器或 GitHub 请求报出的那一行），点「知道了」收起；下次发起更新，或面板以其他方式升级到目标版本后，失败提示自动消失
- 完整输出：`journalctl -u kixdns-panel-update.service -n 200 --no-pager`。更新器以 `systemd-run --collect` 临时 unit 运行，结束后 unit 即被回收，`systemctl status` 查不到它，日志仍在

升级从不需要转换配置：配置文件 `version` 一直是 `1.0`，控制协议一直是 v1，除已移除的「仅安装面板」模式外，任意旧版可以直接覆盖安装。

## GitHub Token（可选）

面板检查版本时调用 GitHub API，匿名配额是每个出口 IP 每小时 60 次。同一公网 IP 下有多台设备时，建议在「系统」页配置只读 Token（Fine-grained 或 Classic PAT 均可）。

- 保存前先调用 GitHub `/rate_limit` 验证
- 单独存放在 `/var/lib/kixdns-panel/github-token`（`0600`），不进数据库、`panel.env`、审计记录或 API 响应
- 只附加到 `api.github.com` 请求；内核包和面板包都从发布页下载，不带认证，所以只读 Token 就够
- 删除后立即恢复匿名

## 运维

```bash
systemctl status kixdns.service kixdns-panel-helper.service kixdns-panel.service
journalctl -u kixdns.service -n 200 --no-pager
journalctl -u kixdns-panel.service -n 200 --no-pager
journalctl -u kixdns-panel-helper.service -n 200 --no-pager
sudo systemctl restart kixdns-panel.service
```

KixDNS 的 unit 以 `RUST_LOG=info,kixdns::engine::phases=warn` 运行：启动、重载、告警照常进 journal，逐请求的应答记录（`dns_response`、`dns_request_finished`）不进。每个查询一行会淹没日志页，还会把客户端 IP 和域名留在 journal 里。临时排查需要逐条记录时，用 `sudo systemctl edit kixdns.service` 写入下面两行再重启 KixDNS；这个覆盖在 unit 之外，升级不会动它，查完记得再用同一命令删掉并重启：

```ini
[Service]
Environment=RUST_LOG=info
```

| 现象 | 排查 |
| --- | --- |
| `address already in use` | 53 端口被占用，见[端口 53](#端口-53)；`ss -lnptu 'sport = :53'` 查看占用者 |
| 控制接口不可用 | 检查 `/run/kixdns/admin.sock`、两个账号的 `kixdns` 组关系和 KixDNS 日志 |
| 服务控制被拒绝 | 检查 `kixdns-panel-helper.service` 与 `/run/kixdns-panel/control.sock` 权限 |
| 在线更新失败 | 系统页显示原因；完整输出用 `journalctl -u kixdns-panel-update.service -n 200 --no-pager`（临时 unit 结束即回收，`systemctl status` 查不到）；失败不会动 KixDNS |
| 日志读取失败 | 确认 `kixdns-panel` 在 `systemd-journal` 组，重启面板使组关系生效 |
| Geo 数据下载失败 | 确认是 HTTPS 直链，且不会重定向到登录页、私网或超过 128 MiB 的文件 |

## 卸载

```bash
sudo kixdns-panel-uninstall
```

卸载器会问两件事：是否保留 KixDNS，是否保留面板配置、数据库、版本库和 Geo 数据。删除配置不可恢复，先备份 `pipeline.json` 和 `panel.db`。

- 迁移安装的主机选择移除增强版，会恢复迁移前的 unit 和启停状态；原来的 KixDNS 用的是没动过的原配置，面板管理的副本随增强版删除。选择保留增强版时副本留在 `/etc/kixdns-panel/kixdns/`，删除面板配置也不删它
- 恢复完成后迁移前的备份随之删掉；保留面板配置时，`panel.env` 记下这台主机的 KixDNS 已不归面板管，以后再运行卸载器不会动它。原来的 KixDNS 要起来并稳定运行才算恢复；恢复中途失败（比如它起不来，或者起来又崩溃）时，备份和面板数据都留着，查明原因后按提示用同样的选项重新运行卸载，就接着恢复。这时先去安装，安装器会拒绝并给出同样的提示
- 迁移时新建的 kixdns 账号和组，恢复并删除面板配置时一起删；恢复时保留了面板配置的，记在 `panel.env` 里，以后删除面板配置时再删。原来就有的不删。账号和组是不是迁移建的，从这一版起迁移时才记下；更早的版本迁移的主机，恢复时 kixdns 账号和组都留着
- 移除面板自己的 KixDNS 而保留面板配置时，`panel.env` 同样记下 KixDNS 已不归面板管：以后再运行卸载器，不会停、不会删同名的 unit（比如之后自己装的 KixDNS，unit 放在哪里都一样，按 systemd 实际加载的认）。之后删除面板配置时，`/etc/kixdns` 里只有面板写的文件才整个删掉，还有别的文件就只删面板的配置、目录交还 root。主机上有 unit 的 `ExecStart` 用 `-c` 或 `--config` 指着 `/etc/kixdns` 里的配置时（比如照 KixDNS 的文档自己装的 KixDNS 用着 `/etc/kixdns/pipeline.json`），这份配置不删，改归 root，组按那个 unit 运行用的账号，卸载器会说明；kixdns 账号还有别的进程或服务在用时，它和 kixdns 组都保留
- 选择移除 KixDNS 时，安装器关闭过的 systemd-resolved 本机监听和 `/etc/resolv.conf` 一并恢复
- 早期「仅安装面板」模式的主机，卸载器始终保留原来的 KixDNS
- 保留 KixDNS、删除面板配置时，面板账号随之删掉。保留的 KixDNS 要用的程序、配置，和配置里写着的面板目录里的文件（比如面板导入的 GeoSite），改归 root，组按它的 unit 运行用的账号（通常是 kixdns，只读、不能改）；查询日志、下载的内核版本、没用到的 Geo 文件等面板数据删掉。不会留下归一个已删账号的文件
- 上次卸载保留了 KixDNS 并删除了配置，再次运行卸载器时 KixDNS 仍然保留，即使指定 `--remove-kixdns`；旧版卸载器留下的、还归已删面板账号的配置，这时也会交还 root
- 保留的程序已经不在、只剩 unit 时（v3.1.1 重复卸载留下的状态），面板创建的 unit 随面板移除，其他 unit 原样保留并给出提示
- 保留的 KixDNS（或者照它的 unit 认出来的 KixDNS）用的配置在 `/etc/kixdns-panel` 里时（比如 v4.3.4 用 `--kixdns-config /etc/kixdns-panel/pipeline.json` 装的），删除面板配置只删别的，这份配置留着，改归 root，组按用着它的 unit，权限不放宽
- 有 KixDNS 的 unit 的配置参数看不出指着哪里（写成变量、相对路径，或者没写）时，`/etc/kixdns` 整个留着，面板的文件改归 root，组和权限不变；别的程序（比如 `sh -c`、mosdns 的相对路径配置）不算
- 卸载以后 `/var/lib/kixdns-panel-backup/` 留着：里面的 `.adopted` 标记说明这台主机已经接手过旧版的记录，`quarantine/` 里是挪走的、不能信的记录（删除面板配置时卸载器会说一声），留给你查看。要彻底清掉：`sudo rm -rf /var/lib/kixdns-panel-backup`。之后再装这一版，`/var/lib/kixdns-panel/` 里的 `external-backup`、`resolved-stub` 会再被当作旧版的记录验一次，所以先确认那里没有这两个名字（删除面板配置时它们已经随状态目录删掉）

无人值守：

```bash
# 只卸面板，保留 KixDNS 和数据
sudo kixdns-panel-uninstall --keep-kixdns --keep-config --yes

# 全部删除
sudo kixdns-panel-uninstall --remove-kixdns --remove-config --yes
```

没有本地命令时：`curl -fsSL https://raw.githubusercontent.com/tuoro/kixdns-panel/main/scripts/uninstall.sh | sudo bash`。旧命令 `sudo bash ./scripts/uninstall.sh --purge` 等同于全部删除。
