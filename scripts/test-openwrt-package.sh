#!/usr/bin/env bash
# OpenWrt 安装包的验收：在 OpenWrt 官方的 rootfs 容器里（procd 当 1 号进程）把 CI 刚打的包从头走一遍。
#   全新安装 → 面板健康 → 在面板里启动内核（接管 53 端口、能解析、.lan 交给 dnsmasq）→ 停止（53 还给 dnsmasq）
#   → 在线更新（本机起一个假的 Release）→ 装到一半失败时整个放回 → 卸载、重装接上原来的数据 → --purge
# 用法：test-openwrt-package.sh <kixdns-panel-openwrt-<架构>.tar.gz> <镜像>
#
# Acceptance of the OpenWrt package: inside OpenWrt's official rootfs container (procd as PID 1) the package CI just built
# goes through its whole life: fresh install → panel healthy → start the kernel from the panel (port 53 taken over, queries
# answered, .lan handed to dnsmasq) → stop (53 back to dnsmasq) → online update (from a fake release served here) → a
# failure halfway put back whole → uninstall and a reinstall that picks the data up again → --purge
# 单引号里的 $ 是留给容器里的 sh 展开的 / The $ inside single quotes is left for the sh in the container to expand
# shellcheck disable=SC2016
set -Eeuo pipefail

PACKAGE=${1:?用法：$0 <安装包 tar.gz> <镜像>}
IMAGE=${2:?用法：$0 <安装包 tar.gz> <镜像>}
NAME=kixdns-openwrt-acceptance
PORT=5738
# 容器自己的 docker 网络，地址事先定好：OpenWrt 里把 eth0 配成静态的 WAN，交给 netifd 管
# The container's own docker network with addresses fixed in advance: inside OpenWrt eth0 is a static WAN that netifd
# manages
NETWORK=kixdns-openwrt-acceptance
SUBNET=172.30.53
WAN_ADDRESS=${SUBNET}.2
HOST_ADDRESS=${SUBNET}.1
WORK="$(mktemp -d)"
SERVER_PID=""
# 容器里的一条命令最多等这么久。正常最慢的是装包：面板起不来时 install.sh 等 90 秒再放回旧的，也在两分钟内
# How long one command inside the container may take. The slowest normal one is an install: when the panel does not come
# up, install.sh waits 90 seconds before putting the old one back, still within two minutes
OWRT_TIMEOUT=${OWRT_TIMEOUT:-180}
# 原来的标准错误另存在 3 号：wait_until 把检查的输出丢掉了，检查卡住时的现场照样要打出来
# The original stderr is kept on descriptor 3: wait_until throws a check's output away, and what a stuck check leaves
# must still be shown
exec 3>&2

log() { printf '\n==> %s\n' "$*"; }
fail() {
  printf '::error::%s\n' "$*" >&2
  exit 1
}

cleanup() {
  local status=$? part
  if ((status != 0)) && docker inspect "${NAME}" >/dev/null 2>&1; then
    printf '\n---- 容器里的日志 / logs from the container ----\n' >&2
    # 一条一条打，每条最多 20 秒：以前一口气打完，有一次卡在中间半个多小时，任务一直挂着，后面的也没打出来
    # One command at a time, twenty seconds each: the dump used to run in one go, and once it stuck halfway for over half an
    # hour, holding the job and hiding everything after it
    for part in 'logread | tail -80' 'tail -40 /var/log/kixdns.log' 'ip addr; ip route' 'netstat -lntup' \
      'nft list ruleset | head -60'; do
      printf '\n$ %s\n' "${part}" >&2
      timeout 20 docker exec "${NAME}" sh -c "${part}" >&2 || printf '（没有打完 / did not finish: exit %s）\n' "$?" >&2
    done
    timeout 20 docker inspect -f '{{json .NetworkSettings.Networks}}' "${NAME}" >&2 || true
  fi
  [[ -z ${SERVER_PID} ]] || kill "${SERVER_PID}" 2>/dev/null || true
  docker rm -f "${NAME}" >/dev/null 2>&1 || true
  docker network rm "${NETWORK}" >/dev/null 2>&1 || true
  rm -rf -- "${WORK}"
}
trap cleanup EXIT

# 容器里的命令到点没有返回：先看卡住的进程还在不在容器里，再判失败，收尾时照常打容器里的日志。docker top 在宿主机上看，
# 不经 docker exec，docker exec 本身卡住时也看得到。以前只能等任务到 15 分钟上限被取消，收尾来不及跑，什么也没留下
# A command in the container did not return in time: see whether the stuck process is still in the container, then fail,
# and cleanup dumps the container's logs as usual. docker top looks from the host without docker exec, so it works even
# when docker exec itself is stuck. Before, the job ran into its 15 minute limit and was cancelled before cleanup could
# run, leaving nothing behind
hung() {
  exec 2>&3
  printf '::error::容器里的命令 %s 秒没有返回：%s\n' "${OWRT_TIMEOUT}" "$1" >&2
  printf '\n---- 容器里的进程 / processes in the container ----\n' >&2
  timeout 20 docker top "${NAME}" -eo pid,ppid,stat,etime,args >&2 ||
    printf '（没有打完 / did not finish: exit %s）\n' "$?" >&2
  waits
  exit 1
}

# 卡住的几次都是 ubus 不应答，procd、netifd、logd 一起不回：从宿主机看 ubus 两头和这几个服务在内核里等什么（状态、等待点、
# 系统调用、内核栈），再看容器里 unix 套接字的积压。这些要 root，CI 上有免密码 sudo；别处读不到就照实说一句，不卡住收尾
# Every hang so far was ubus going unanswered, with procd, netifd and logd silent at once: from the host, see what both ends of
# ubus and these services wait for in the kernel (state, wait channel, system call, kernel stack), then the backlog on the
# container's unix sockets. These need root, which CI has through passwordless sudo; elsewhere an unreadable one is said as
# such, and nothing holds up the cleanup
waits() {
  local pid comm ubusd=''
  printf '\n---- 这几个进程在内核里等什么 / what these processes wait for in the kernel ----\n' >&2
  while read -r pid comm; do
    [[ ${comm} == ubusd ]] && ubusd=${pid}
    printf '\n# %s（宿主机 pid / host pid %s）\n' "${comm}" "${pid}" >&2
    timeout 5 sudo -n grep -h '^State:' "/proc/${pid}/status" >&2 2>/dev/null || printf 'State: 读不到 / unreadable\n' >&2
    printf 'wchan: %s\n' "$(timeout 5 sudo -n cat "/proc/${pid}/wchan" 2>/dev/null || echo '读不到 / unreadable')" >&2
    printf 'syscall: %s\n' "$(timeout 5 sudo -n cat "/proc/${pid}/syscall" 2>/dev/null || echo '读不到 / unreadable')" >&2
    timeout 5 sudo -n cat "/proc/${pid}/stack" >&2 2>/dev/null || printf '内核栈读不到 / kernel stack unreadable\n' >&2
  done < <(timeout 20 docker top "${NAME}" -eo pid,comm 2>/dev/null |
    awk 'NR > 1 && $2 ~ /^(ubusd|ubus|procd|logd|logread|netifd|rpcd|dnsmasq|ujail)$/ { print $1, $2 }')
  [[ -n ${ubusd} ]] || return 0
  printf '\n---- 容器里 unix 套接字的积压 / backlog on the container unix sockets (ss -xp) ----\n' >&2
  timeout 10 sudo -n nsenter -t "${ubusd}" -n ss -xp >&2 2>/dev/null || printf '（没有打完 / did not finish: exit %s）\n' "$?" >&2
}

# 在容器里跑一段 sh，最多 OWRT_TIMEOUT 秒 / Run a piece of sh inside the container, for at most OWRT_TIMEOUT seconds
owrt() {
  local status=0 started=${SECONDS}
  timeout -k 10 "${OWRT_TIMEOUT}" docker exec "${NAME}" sh -c "$1" || status=$?
  # 124 是 timeout 到点停下了它，137 是停不下来又强杀；命令自己也可能回 137（因为内存被杀），所以还要看用了多久
  # 124 means timeout stopped it when time was up, 137 that it had to kill it; the command may return 137 itself (killed
  # for memory), so the time taken decides
  if ((status == 124 || status == 137)) && ((SECONDS - started >= OWRT_TIMEOUT)); then
    hung "$1"
  fi
  return "${status}"
}

# 等到条件成立，最多这么多秒 / Wait until the condition holds, for at most this many seconds
wait_until() {
  local seconds=$1 what=$2
  shift 2
  for ((i = 0; i < seconds; i++)); do
    if "$@" >/dev/null 2>&1; then return 0; fi
    sleep 1
  done
  fail "${seconds} 秒内没有等到：${what}"
}

# 面板接口：带着会话 cookie 和 CSRF 头 / The panel API, with the session cookie and the CSRF header
api() {
  local method=$1 path=$2 body=${3:-}
  local csrf
  csrf="$(awk '$6 == "kixdns_csrf" { print $7 }' "${WORK}/cookies" 2>/dev/null | tail -n 1)"
  local -a args=(-sS --max-time 60 -b "${WORK}/cookies" -c "${WORK}/cookies" -X "${method}" -H "x-csrf-token: ${csrf}")
  [[ -z ${body} ]] || args+=(-H 'content-type: application/json' --data "${body}")
  curl "${args[@]}" -w '\n%{http_code}' "http://${PANEL}/api/v1${path}"
}
# 接口回的 HTTP 状态码（最后一行）/ The HTTP status (last line) of an API answer
status_of() { tail -n 1 <<<"$1"; }

kernel_on_53() { owrt 'netstat -lnup 2>/dev/null | grep -E "[:.]53[[:space:]]" | grep -q kixdns'; }
dnsmasq_on() { owrt "netstat -lnup 2>/dev/null | grep -E '[:.]$1[[:space:]]' | grep -q dnsmasq"; }
resolves() { owrt "nslookup $1 127.0.0.1 2>/dev/null | grep -q '^Address: ${2:-}'"; }

main() {
  [[ -f ${PACKAGE} ]] || fail "找不到安装包 ${PACKAGE}"
  local package_name
  package_name="$(basename "${PACKAGE}" .tar.gz)"

  log "启动 OpenWrt 容器 ${IMAGE}"
  # 默认的网络配置会把容器的 eth0 收进 br-lan、换成 192.168.1.1，容器就断网了，宿主机也连不上它（preinit 收尾时也会清掉
  # eth0 上的地址）。照真路由器的样子来：LAN 是一个空网桥（照样有 192.168.1.1，dnsmasq 照样在上面发 DHCP），eth0 是静态的
  # WAN，地址、网关、DNS 都交给 netifd
  # The default network config takes the container's eth0 into br-lan as 192.168.1.1, cutting the container off and the
  # host from it (the end of preinit flushes eth0's addresses too). It is set up as on a real router: the LAN is an empty
  # bridge (still 192.168.1.1, still served by dnsmasq) and eth0 a static WAN whose address, gateway and DNS netifd manages
  cat >"${WORK}/network" <<UCI
config interface 'loopback'
	option device 'lo'
	option proto 'static'
	option ipaddr '127.0.0.1/8'

config globals 'globals'
	option ula_prefix 'fd00:6b69:7864::/48'

config device
	option name 'br-lan'
	option type 'bridge'
	option bridge_empty '1'

config interface 'lan'
	option device 'br-lan'
	option proto 'static'
	option ipaddr '192.168.1.1/24'
	option ip6assign '60'

config interface 'wan'
	option device 'eth0'
	option proto 'static'
	option ipaddr '${WAN_ADDRESS}/24'
	option gateway '${HOST_ADDRESS}'
	list dns '1.1.1.1'
UCI
  # 防火墙不归这里验：全部放行，宿主机才连得上面板。启动以后再关不行，LAN 起来时它会重新加载
  # The firewall is not under test here: everything is accepted, so the host reaches the panel. Stopping it after boot is
  # not enough, as it reloads when the LAN comes up
  cat >"${WORK}/firewall" <<'UCI'
config defaults
	option input 'ACCEPT'
	option output 'ACCEPT'
	option forward 'ACCEPT'
UCI
  docker network create --subnet "${SUBNET}.0/24" --gateway "${HOST_ADDRESS}" "${NETWORK}" >/dev/null
  # 盖上 /proc/kmsg：--privileged 下容器里的 /proc/kmsg 就是宿主机的，logd 读到的是宿主机内核消息；宿主机上还有别的读者时，
  # 消息会在 logd 查到可读和真正读之间被拿走，logd 就卡在读上等下一条，/dev/log 没人收，procd 写日志卡住、ubus 全超时
  # （2026-11 以来偶发的卡死）。容器里 procd 不重新挂 /proc，所以 exec init 之前盖的一直有效；盖成 /dev/null 以后 logd 只是
  # 收不到内核消息。mount 失败就别起 init：容器退出，「procd 和 ubus 起来」那一步会明确失败
  # Cover /proc/kmsg: with --privileged the container's /proc/kmsg is the host's, so logd reads the host's kernel messages; another
  # reader on the host can take a message between logd's check and its read, and logd then sleeps until the next host message,
  # /dev/log goes unread, procd blocks writing a log line and every ubus call times out (the hangs since 2026-11). procd does not
  # remount /proc in a container, so what is mounted before exec init stays; with /dev/null logd only misses kernel messages. Do
  # not start init when the mount fails: the container exits and the procd and ubus step fails outright
  docker create --name "${NAME}" --network "${NETWORK}" --ip "${WAN_ADDRESS}" --privileged "${IMAGE}" \
    /bin/sh -c 'mount -o bind /dev/null /proc/kmsg && exec /sbin/init' >/dev/null
  docker cp "${WORK}/network" "${NAME}:/etc/config/network"
  docker cp "${WORK}/firewall" "${NAME}:/etc/config/firewall"
  docker start "${NAME}" >/dev/null
  wait_until 60 "procd 和 ubus 起来" owrt 'ubus call system board'
  owrt 'grep DISTRIB_DESCRIPTION /etc/openwrt_release'
  wait_until 30 "WAN 起来、宿主机连得上容器" ping -c 1 -W 1 "${WAN_ADDRESS}"
  # 让面板听所有地址，宿主机才连得上 / The panel listens on every address, so the host can reach it
  owrt "touch /etc/config/kixdns-panel; uci set kixdns-panel.main=panel; uci set kixdns-panel.main.bind='0.0.0.0:${PORT}'; uci commit kixdns-panel"
  PANEL="${WAN_ADDRESS}:${PORT}"
  # dnsmasq 认得的一个主机名，用来看 .lan 有没有交给它 / A host name dnsmasq knows, to see whether .lan reaches it
  owrt 'echo "10.9.9.9 probehost" >> /etc/hosts; /etc/init.d/dnsmasq restart'
  wait_until 20 "dnsmasq 在 53 上" dnsmasq_on 53

  log "全新安装"
  # OpenWrt 启动时在 /tmp 挂上内存盘，docker cp 拷到 /tmp 的会被它盖住：放在 /root / OpenWrt mounts a RAM disk on /tmp at boot,
  # hiding whatever docker cp put there: /root it is
  docker cp "${PACKAGE}" "${NAME}:/root/package.tar.gz"
  owrt "mkdir -p /root/package && tar -xzf /root/package.tar.gz -C /root/package && cd /root/package/${package_name} && sh install.sh"
  owrt 'for s in kixdns-panel kixdns-panel-helper; do ubus call service list "{\"name\":\"$s\"}" | grep -q "\"running\": true" || exit 1; done'
  local version
  version="$(curl -sS --max-time 10 "http://${PANEL}/api/v1/health" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"
  [[ -n ${version} ]] || fail "面板没有答出健康检查"
  printf '面板 %s 已就绪\n' "${version}"
  owrt '[ ! -e /etc/rc.d/S95kixdns ] && grep -q "\[::\]:53" /etc/kixdns/pipeline.json' || fail "新装时内核不该开机自启，默认配置要听 [::]:53"

  log "初始化管理员、登录"
  local password
  password="$(head -c 18 /dev/urandom | base64 | tr -d '/+=')"
  curl -sS --max-time 10 -c "${WORK}/cookies" -H 'content-type: application/json' \
    --data "{\"username\":\"admin\",\"password\":\"${password}\"}" "http://${PANEL}/api/v1/setup" >/dev/null
  [[ $(status_of "$(api GET /auth/session)") == 200 ]] || fail "初始化以后没有登录上"

  log "在面板里启动内核：接管 53 端口"
  local answer
  answer="$(api POST /service/start)"
  [[ $(status_of "${answer}") == 200 ]] || fail "面板启动内核失败：${answer}"
  wait_until 20 "内核在 53 上" kernel_on_53
  owrt 'grep -q "^Max open files *65536 *65536 " "/proc/$(pidof kixdns)/limits"' || fail "内核的描述符上限没有设成 65536"
  dnsmasq_on 5353 || fail "dnsmasq 没有挪到 5353"
  owrt '[ "$(uci -q get kixdns-panel.handover)" = dnsmasq ] && uci -q get dhcp.lan.dhcp_option | grep -q "6,0.0.0.0"' ||
    fail "接管记录或 DHCP 的 DNS 选项不对"
  wait_until 20 "经内核解析 probehost.lan（.lan 交给 dnsmasq）" resolves probehost.lan 10.9.9.9
  wait_until 20 "经内核解析 example.com" resolves example.com
  owrt 'nslookup example.com ::1 2>/dev/null | grep -q "^Address: "' || fail "内核没有在 IPv6 上答"
  [[ $(api GET /overview) == *'"flow":{"enabled":true'* ]] || fail "新装的内核没有开着智能流控"

  log "在面板里停止内核：53 还给 dnsmasq"
  answer="$(api POST /service/stop)"
  [[ $(status_of "${answer}") == 200 ]] || fail "面板停止内核失败：${answer}"
  wait_until 20 "dnsmasq 回到 53" dnsmasq_on 53
  owrt '[ -z "$(uci -q get kixdns-panel.handover)" ] && [ -z "$(uci -q get dhcp.@dnsmasq[0].port)" ] &&
    ! uci -q get dhcp.lan.dhcp_option | grep -q "6,0.0.0.0" && [ ! -e /etc/rc.d/S95kixdns ]' ||
    fail "停止以后没有原样还回去"
  wait_until 20 "经 dnsmasq 解析 probehost.lan" resolves probehost.lan 10.9.9.9

  log "在线更新：本机放一个假的 Release"
  # 包里补上 PANEL_RELEASE（PR 上打的包没有），重写校验表 / The package gains PANEL_RELEASE (packages built on pull requests
  # lack it), and its checksum list is written again
  owrt "cd /root/package/${package_name} && printf 'v%s\n' '${version}' > PANEL_RELEASE &&
    find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sha256sum > SHA256SUMS &&
    cd /root/package && tar -czf /root/release.tar.gz ${package_name}"
  # 更新器从资产编号的地址下载（GitHub API 的 /releases/assets/<编号>），这里给它编号 7
  # The updater downloads from the asset id's address (the GitHub API's /releases/assets/<id>); here the id is 7
  mkdir -p "${WORK}/release/assets"
  docker cp "${NAME}:/root/release.tar.gz" "${WORK}/release/assets/7"
  local gateway=${HOST_ADDRESS} digest size
  digest="$(sha256sum "${WORK}/release/assets/7" | cut -d' ' -f1)"
  size="$(stat -c %s "${WORK}/release/assets/7")"
  cat >"${WORK}/release/release.json" <<JSON
{"tag_name":"v${version}","assets":[{"id":7,"name":"${package_name}.tar.gz","state":"uploaded","size":${size},
"digest":"sha256:${digest}","browser_download_url":"http://${gateway}:8765/download/v${version}/${package_name}.tar.gz"}]}
JSON
  (cd "${WORK}/release" && exec python3 -m http.server 8765 --bind 0.0.0.0) >/dev/null 2>&1 3>&- &
  SERVER_PID=$!
  owrt "sed -i -e 's|^RELEASE_API=.*|RELEASE_API=\"http://${gateway}:8765/release.json\"|' \
    -e 's|^DOWNLOAD_PREFIX=.*|DOWNLOAD_PREFIX=\"http://${gateway}:8765/download\"|' \
    -e 's|^ASSET_API=.*|ASSET_API=\"http://${gateway}:8765/assets\"|' /usr/libexec/kixdns-panel-update"
  wait_until 10 "假的 Release 能取到" owrt "uclient-fetch -q -O /dev/null http://${gateway}:8765/release.json"
  owrt '/etc/init.d/kixdns-panel-update start'
  wait_until 120 "在线更新完成" owrt 'grep -q "\"complete\"" /var/lib/kixdns-panel-update/status.json'
  owrt 'cat /var/lib/kixdns-panel-update/status.json; echo'
  owrt "grep -q '^KIXDNS_PANEL_INSTALLED_RELEASE=v${version}$' /etc/kixdns-panel/panel.env" || fail "panel.env 没有记下 v${version}"
  wait_until 30 "更新后面板健康" curl -sSf --max-time 10 "http://${PANEL}/api/v1/health"

  log "装到一半失败：整个放回原来的面板"
  owrt "cd /root/package/${package_name} && sed -i 's|command /usr/bin/kixdns-panel-server|command /usr/bin/kixdns-panel-server-missing|' init/kixdns-panel.init"
  if owrt "cd /root/package/${package_name} && PANEL_WAIT_SECONDS=20 sh install.sh --panel-only-update"; then
    fail "坏的包装上了"
  fi
  wait_until 30 "放回以后面板健康" curl -sSf --max-time 10 "http://${PANEL}/api/v1/health"
  owrt 'grep -q "command /usr/bin/kixdns-panel-server$" /etc/init.d/kixdns-panel' || fail "init 脚本没有放回"

  log "卸载：配置和数据留着，重装接上"
  answer="$(api POST /service/start)"
  [[ $(status_of "${answer}") == 200 ]] || fail "面板启动内核失败：${answer}"
  wait_until 20 "内核在 53 上" kernel_on_53
  owrt 'sh /usr/libexec/kixdns-panel-uninstall'
  wait_until 20 "卸载以后 dnsmasq 回到 53" dnsmasq_on 53
  owrt '! ls /usr/bin/kixdns* /etc/init.d/kixdns* /etc/rc.d/*kixdns* 2>/dev/null && [ -f /etc/kixdns-panel/panel.db ]' ||
    fail "卸载以后程序没删干净，或者数据没留下"
  owrt "cd /root/package/${package_name} && sed -i 's/kixdns-panel-server-missing/kixdns-panel-server/' init/kixdns-panel.init && sh install.sh"
  [[ $(curl -sS --max-time 10 "http://${PANEL}/api/v1/setup") == *'"required":false'* ]] || fail "重装以后没有接上原来的数据库"

  log "卸载 --purge"
  owrt 'sh /usr/libexec/kixdns-panel-uninstall --purge'
  owrt '! ls -d /etc/kixdns-panel /etc/kixdns /etc/config/kixdns-panel 2>/dev/null' || fail "--purge 没有删干净"
  dnsmasq_on 53 || fail "--purge 以后 dnsmasq 不在 53 上"

  log "一键安装：经管道运行，从上面那个假的 Release 装，顺手启动内核"
  # 包里带的就是同一个脚本（装到 /usr/libexec/kixdns-panel-update）；只把它要连的地址指到这里
  # The package carries the same script (installed as /usr/libexec/kixdns-panel-update); only its addresses point here
  owrt "sed -e 's|^RELEASE_API=.*|RELEASE_API=\"http://${gateway}:8765/release.json\"|' \
    -e 's|^DOWNLOAD_PREFIX=.*|DOWNLOAD_PREFIX=\"http://${gateway}:8765/download\"|' \
    -e 's|^ASSET_API=.*|ASSET_API=\"http://${gateway}:8765/assets\"|' \
    /root/package/${package_name}/libexec/kixdns-panel-update > /root/one-click.sh"
  owrt "touch /etc/config/kixdns-panel; uci set kixdns-panel.main=panel; uci set kixdns-panel.main.bind='0.0.0.0:${PORT}'; uci commit kixdns-panel"
  owrt 'cat /root/one-click.sh | sh -s -- --start-dns'
  [[ $(curl -sS --max-time 10 "http://${PANEL}/api/v1/health") == *"\"version\":\"${version}\""* ]] || fail "一键安装以后面板没有答出 ${version}"
  owrt "grep -q '^KIXDNS_PANEL_INSTALLED_RELEASE=v${version}$' /etc/kixdns-panel/panel.env" || fail "一键安装没有记下 v${version}"
  wait_until 20 "一键安装以后内核在 53 上" kernel_on_53
  dnsmasq_on 5353 || fail "一键安装 --start-dns 以后 dnsmasq 没有挪到 5353"
  owrt 'cat /root/one-click.sh | sh' | grep -q '已经装着' || fail "同一版本再运行一键安装，应该说已经装着、不再重装"

  log "通过"
}

main "$@"
