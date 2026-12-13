import { describe, expect, it } from 'vitest'
import { CONFIG_BOOTSTRAP_V1, CONFIG_LOCAL_CLIENTS_ONLY_V1, CONFIG_SERVE_STALE_TTL_RESET_V2, RETIRED_SETTINGS, SETTING_SECTIONS, geoSummary, retiredIn, settingName, settingNames, settingSections, settingValues } from './schema'

// 查询排行一直开着、客户端地址照原样记：基础设置里没有这两个开关
// Rankings are always on with whole client addresses: the settings carry neither switch
describe('查询排行没有开关', () => {
  it('基础设置里没有统计和脱敏', () => {
    const keys = SETTING_SECTIONS.flatMap((section) => section.fields.map((field) => field.key))
    expect(keys).not.toContain('statistics_enabled')
    expect(keys).not.toContain('statistics_anonymize_client_ip')
  })
})

// 内核的 TCP、DoT 连接一出错就重建，这一项不起作用，不摆在表单里让人调 / The kernel rebuilds a TCP or DoT connection on its first error, so the
// setting has no effect and the form does not offer it
describe('TCP 错误阈值不在表单里', () => {
  it('基础设置里没有这一项，说起它时还叫 TCP 错误阈值', () => {
    const keys = SETTING_SECTIONS.flatMap((section) => section.fields.map((field) => field.key))
    expect(keys).not.toContain('tcp_health_check_error_threshold')
    expect(settingName('tcp_health_check_error_threshold')).toBe('TCP 错误阈值')
  })
})

// 那几个数字已被智能流控替代，内核运行时自己判断，表单只留开关（配置里写了的值原样保留，但不再生效）
// Smart flow control replaced those numbers and the kernel judges at run time, so the form keeps only the switch
// (a value written in the config is kept as it is but has no effect)
describe('智能流控只有一个开关', () => {
  it('这一组里没有那几个数字', () => {
    const flow = SETTING_SECTIONS.find((section) => section.id === 'flow-control')
    expect(flow?.fields.map((field) => field.key)).toEqual(['flow_control_enabled'])
  })
})

describe('高级规则的选项说面板的话', () => {
  // 允许留下的英文：协议、记录类型、响应码这些本来就这么叫的 / English allowed to stay: names that are spelled this way anyway
  const ALLOWED = new Set(['GeoSite', 'GeoIP', 'EDNS', 'TXT', 'CNAME', 'REFUSED', 'NXDOMAIN', 'TTL', 'MMDB', 'DAT'])
  it('条件、动作、组合方式的名字里没有内核的英文', async () => {
    const { ACTION_TYPES, MATCHER_DEFINITIONS, MATCH_OPERATORS } = await import('./schema')
    const labels = [...ACTION_TYPES, ...MATCH_OPERATORS, ...Object.values(MATCHER_DEFINITIONS).flat()].map((item) => item.label)
    const english = labels.flatMap((label) => label.match(/[A-Za-z]{3,}/g) ?? []).filter((word) => !ALLOWED.has(word))
    expect(english).toEqual([])
  })
})

describe('提示条里的设置名', () => {
  it('用表单里的名字、去掉单位；只能在 JSON 里改的照表单的叫法起名', () => {
    expect(settingName('tcp_connection_max_age_seconds')).toBe('TCP 最大存活')
    expect(settingName('doh_health_check_error_threshold')).toBe('DoH 错误阈值')
    expect(settingName('tcp_health_check_error_threshold')).toBe('TCP 错误阈值')
    expect(settingName('some_future_setting')).toBe('some_future_setting')
  })
  it('三个以内都写出来，再多写前三个和一共几项；一个名字里不断行', () => {
    expect(settingNames(['bind_udp', 'cache_capacity'])).toBe('UDP\u00a0监听地址、缓存容量')
    expect(settingNames(['bind_udp', 'bind_tcp', 'cache_capacity', 'tcp_pool_size']))
      .toBe('UDP\u00a0监听地址、TCP\u00a0监听地址、TCP\u00a0连接池等\u00a04\u00a0项')
  })
  it('按表单里的先后排；智能流控那几项合成一项；确认框全写', () => {
    // 内核的顺序是证书、私钥、路径，表单里路径在前 / The kernel lists cert, key, path; the form has the path first
    expect(settingNames(['doh_tls_cert', 'doh_tls_key', 'doh_path'])).toBe('DoH\u00a0查询路径、DoH\u00a0TLS\u00a0证书、DoH\u00a0TLS\u00a0私钥')
    expect(settingNames(['flow_control_latency_threshold_ms', 'bind_udp', 'flow_control_enabled'])).toBe('UDP\u00a0监听地址、智能流控')
    const five = ['bind_udp', 'bind_tcp', 'cache_capacity', 'tcp_pool_size', 'doq_pool_size']
    expect(settingNames(five, { all: true })).toBe('UDP\u00a0监听地址、TCP\u00a0监听地址、TCP\u00a0连接池、DoQ\u00a0连接池、缓存容量')
  })
  it('名字里的连字符后不断行 / no break after a hyphen in a name', () => {
    expect(settingNames(['doq_enable_0rtt'])).toBe('DoQ\u00a00-\u2060RTT')
  })
  it('退回时写出每一项改回的值，带单位；没写的照表单说默认是什么；智能流控合成一项', () => {
    // 名字和值粘在一起，只有长的值（路径）可以和名字分开 / Name and value stay together; only a long value (a path) may part from its name
    expect(settingValues({ bind_udp: '0.0.0.0:53', cache_capacity: null, doq_keepalive_interval_ms: 15000, doq_enable_0rtt: null, bind_doh: null, dashmap_shards: null }))
      .toBe('UDP\u00a0监听地址\u00a00.0.0.0:53、DoH\u00a0监听地址\u00a0留空、DoQ\u00a0保活间隔\u00a015000\u00a0毫秒、DoQ\u00a00-\u2060RTT\u00a0默认开启、缓存容量\u00a0默认\u00a010000\u00a0条、缓存分片数\u00a0自动')
    expect(settingValues({ doh_tls_cert: '/etc/kixdns/certs/home.pem' })).toBe('DoH\u00a0TLS\u00a0证书 /etc/kixdns/certs/home.pem')
    expect(settingValues({ flow_control_enabled: null, flow_control_max_permits: 512 })).toBe('智能流控\u00a0默认关闭')
    expect(settingValues({ flow_control_enabled: true })).toBe('智能流控\u00a0开启')
    expect(settingValues({ flow_control_max_permits: 512 })).toBe('智能流控的几项数值')
    expect(settingValues({ doh_health_check_error_threshold: null })).toBe('DoH\u00a0错误阈值\u00a0默认值')
    // 监听地址的默认端口随内核版本不同，不写具体是哪个 / The listen addresses' default port differs by kernel version, so none is named
    expect(settingValues({ bind_udp: null, bind_tcp: null })).toBe('UDP\u00a0监听地址\u00a0默认值、TCP\u00a0监听地址\u00a0默认值')
  })
})

// 设置列表上 Geo 数据那一行要和点进去看到的一致 / The Geo row on the settings list matches what opening it shows
describe('设置列表上 Geo 数据那一行', () => {
  it('GeoIP 的 MMDB 和 DAT 配了哪个都算已配置', () => {
    expect(geoSummary({})).toEqual(['GeoIP 未配置', 'GeoSite 0 个文件'])
    expect(geoSummary({ geoip_dat_path: '/var/lib/kixdns/geoip.dat' })[0]).toBe('GeoIP 已配置')
    expect(geoSummary({ geoip_db_path: '/var/lib/kixdns/country.mmdb' })[0]).toBe('GeoIP 已配置')
    expect(geoSummary({ geoip_db_path: '', geoip_dat_path: '  ' })[0]).toBe('GeoIP 未配置')
  })
  it('GeoSite 只数填了的，刚添加还空着的那一行不算', () => {
    expect(geoSummary({ geosite_data_paths: ['/var/lib/kixdns/geosite.dat', ''] })[1]).toBe('GeoSite 1 个文件')
    expect(geoSummary({ geosite_data_paths: 'not a list' })[1]).toBe('GeoSite 0 个文件')
  })
})

// 照内核报的能力读设置：要能力的没写就不列，写了照样列；默认值和名字随能力换
// Settings read by the kernel's capabilities: one needing a capability is listed only when written; defaults and labels follow capabilities
describe('设置照内核的能力读', () => {
  const field = (capabilities: string[], key: string, settings: Record<string, unknown> = {}) =>
    settingSections(capabilities, settings).flatMap((section) => section.fields).find((item) => item.key === key)
  it('引导 DNS 要 config_bootstrap_v1：没有时不列，配置里写了的照样列出来，好清空', () => {
    expect(field([CONFIG_BOOTSTRAP_V1], 'bootstrap')?.label).toBe('引导 DNS')
    expect(field([], 'bootstrap')).toBeUndefined()
    expect(field([], 'bootstrap', { bootstrap: '223.5.5.5:53' })?.label).toBe('引导 DNS')
    expect(field([CONFIG_BOOTSTRAP_V1], 'bootstrap')?.title).toContain('接管了 53 端口')
  })
  it('只回答本地网络的查询要 config_local_clients_only_v1：有才列出来、默认关，没有时写了的照样列出来，好在设置里关掉', () => {
    const toggle = field([CONFIG_LOCAL_CLIENTS_ONLY_V1], 'local_clients_only')
    expect([toggle?.label, toggle?.type, toggle?.default]).toEqual(['只回答本地网络的查询', 'boolean', false])
    expect(toggle?.title).toContain('公网来的查询一律不回应')
    expect(toggle?.title).toContain('[::]')
    expect(toggle?.title).toContain('改了不用重启')
    expect(field([], 'local_clients_only')).toBeUndefined()
    expect(field([], 'local_clients_only', { local_clients_only: true })?.label).toBe('只回答本地网络的查询')
    // 两个监听地址之后、DoH 之前 / After the two listen addresses, before DoH
    const keys = settingSections([CONFIG_LOCAL_CLIENTS_ONLY_V1], {}).find((section) => section.id === 'network')!.fields.map((item) => item.key)
    expect(keys.slice(0, 4)).toEqual(['bind_udp', 'bind_tcp', 'local_clients_only', 'bind_doh'])
  })
  it('刷新失败后重新计时：新内核默认关，旧内核照旧默认开、每用一次就重新计时', () => {
    const v2 = field([CONFIG_SERVE_STALE_TTL_RESET_V2], 'serve_stale_ttl_reset')
    expect([v2?.label, v2?.default]).toEqual(['刷新失败后重新计时', false])
    expect(v2?.title).toContain('后台刷新失败以后')
    const old = field([], 'serve_stale_ttl_reset')
    expect([old?.label, old?.default]).toEqual(['每用一次旧结果就重新计时', true])
    expect(old).not.toHaveProperty('capability')
  })
  // 别的文字框清空就是没写、内核用默认值；默认上游清空了要人填一个，不悄悄换成 1.1.1.1:53 / Any other text box cleared is unset with the
  // kernel's default; a cleared 默认上游 wants an address, not a quiet 1.1.1.1:53
  it('只有默认上游清空时照写成空的', () => {
    expect(SETTING_SECTIONS.flatMap((section) => section.fields).filter((item) => item.keepsEmpty).map((item) => item.key)).toEqual(['default_upstream'])
  })
  it('监听地址不写默认端口，占位写「内核默认」', () => {
    for (const key of ['bind_udp', 'bind_tcp']) {
      const bind = field([], key)
      expect(bind?.default).toBeUndefined()
      expect(bind?.placeholder).toBe('内核默认')
    }
  })
  it('别的字段和表单里的一样，不随能力变', () => {
    const gated = ['bootstrap', 'local_clients_only', 'serve_stale_ttl_reset']
    const plain = (capabilities: string[]) => settingSections(capabilities, {}).flatMap((section) => section.fields).filter((item) => !gated.includes(item.key))
    expect(plain([])).toEqual(plain([CONFIG_BOOTSTRAP_V1, CONFIG_LOCAL_CLIENTS_ONLY_V1, CONFIG_SERVE_STALE_TTL_RESET_V2]))
    expect(plain([])).toEqual(SETTING_SECTIONS.flatMap((section) => section.fields).filter((item) => !gated.includes(item.key)))
  })
})

// 内核不再读的旧设置（和内核对得上见 settings-kernel-fixtures.test.ts）：表单里没有，说起来有名字，按写的顺序认出来
// Settings the kernel no longer reads (matched with the kernel in settings-kernel-fixtures.test.ts): not in the form, named when spoken of,
// found in the order written
describe('退役的旧设置', () => {
  it('表单里一项也没有，每项都有面板的名字（智能流控那几个数字除外）', () => {
    const keys = SETTING_SECTIONS.flatMap((section) => section.fields.map((field) => field.key))
    expect(RETIRED_SETTINGS.filter((key) => keys.includes(key))).toEqual([])
    expect(RETIRED_SETTINGS.filter((key) => !key.startsWith('flow_control_')).map(settingName))
      .toEqual(['预取', 'TCP 错误阈值', '查询统计', '客户端地址脱敏', 'GeoIP 自动转换', 'GeoIP 国家过滤'])
  })
  it('按写的顺序认出来，别的设置不算', () => {
    expect(retiredIn({ cache_capacity: 1, statistics_enabled: true, flow_control_enabled: true, flow_control_max_permits: 512 })).toEqual(['statistics_enabled', 'flow_control_max_permits'])
    expect(retiredIn({})).toEqual([])
  })
})
