# 配置能力契约

**简体中文** | [English](config-capabilities.en.md)

配置能力用于判断某个 KixDNS 二进制是否理解特定配置字段。能力名称描述行为，不绑定版本号、提交或补丁集编号。

## 两类声明

运行中的 KixDNS 通过 `GET /v1/health` 的 `capabilities` 返回能力。面板配置页据此决定字段是否可编辑，后端在预验证、保存和历史恢复前再次强制检查。

尚未启动的内核包通过包内 `KIXDNS_CAPABILITIES.json` 声明配置能力：

```json
{
  "schema_version": 1,
  "config_capabilities": [
    "config_bootstrap_v1",
    "config_local_clients_only_v1",
    "config_panel_block_v1",
    "config_qtype_names_v1",
    "config_query_stats_v1",
    "config_serve_stale_ttl_reset_v2",
    "config_static_cname_response_v1"
  ]
}
```

该文件与二进制和来源说明 `KIXDNS_SOURCE.json` 一起写入 `SHA256SUMS`；fork 发布的 `manifest.json` 也列出同一份能力。面板下载前先用清单的能力预检，下载后核对清单摘要和包内摘要，确认包内能力与清单一致，再将能力保存到本地版本清单 v5。旧内核包或旧本地清单没有该字段时按空能力处理，不根据版本号猜测。

## 当前注册表

| 配置能力 | 受控字段 | 运行时兼容别名 |
| --- | --- | --- |
| `config_query_stats_v1` | 不再受控：`settings.statistics_enabled`、`settings.statistics_anonymize_client_ip` 只对旧内核起作用，面板不再提供这两个开关，也不因它们挡住保存（见控制协议的「查询统计配置」） | `stats_top_v1` |
| `config_static_cname_response_v1` | 任一规则动作列表（`actions`、`response_actions_on_match`、`response_actions_on_miss`，含 `background_refresh_rule`）中的 `static_cname_response` | 无 |
| `config_panel_block_v1` | 不受控，只作说明：顶层的 `panel` 是面板放整份模型的那一块，面板保存的配置都带着它，不挡保存和切换。2026.11.23.11 以前的内核按忽略处理；2026.11.23.11 到 2026.11.25.27 的把它当不认的键拒收，保存时内核的 `/v1/config/validate` 拒绝，面板照这次拒收提示把内核更新到最新；有这项能力的内核接受它 | 无 |
| `config_bootstrap_v1` | `settings.bootstrap`（引导 DNS），写了就算，空字符串也算。2026.11.23.11 以前的内核悄悄忽略它，到 2026.11.23.49 当不认的键拒收 | 无 |
| `config_local_clients_only_v1` | `settings.local_clients_only`（只回答本地网络的查询），写了就算，`false` 也算。以前的内核没有这项设置，把它当不认的键：重载和校验拒收整份配置，启动时只记一条问题、照样加载。设置页在表单里关掉这一项就是不写它（写着的 `false` 老内核也不收）。保存时页面先预检，在记下新版本之前就挡下并说出路（内核没连上、延后保存时才会先记下一版，到应用时挡下、标成失败）；恢复历史版本时先记下一版，应用前挡下，这一版标成失败并写出路，在用的配置不变；切换内核版本时在停服务和换二进制之前挡下，换不成 | 无 |
| `config_qtype_names_v1` | `qtype`、`response_type` 匹配器的值不在 A、AAAA、CNAME、MX、TXT、NS、PTR、SRV、SOA、OPT 这十种里（不分大小写；`pipeline_select`、每条规则和 `background_refresh_rule` 里的都算），比如 HTTPS、SVCB、`TYPE65`。以前的内核编译不过这样的配置 | 无 |
| `config_serve_stale_ttl_reset_v2` | 不受控：新旧内核都认 `settings.serve_stale_ttl_reset`，不挡保存和切换。有这项能力的内核默认关，开了是「过期应答的后台刷新失败以后，从失败时起重新计时」；没有的默认开，开了是「每交出一次过期应答就重新计时」。设置表单按它决定默认值和说法 | 无 |

`static_cname_response` 是上游 KixDNS 自带的动作（固定 CNAME 应答），能力只声明这个二进制认得它；面板的域名映射和「固定 CNAME」动作都依赖它。不支持时，这个动作和域名映射模板不出现；已有的映射原样保留，域名映射页提示先更新或切换内核。字段类能力按 JSON Pointer 检查，动作类能力按动作的 `type` 检查，查询类型按 `qtype`、`response_type` 匹配器的值检查。

兼容别名只用于识别已经运行的旧增强版。目标版本切换预检只信任经摘要校验的内核包能力或本地版本清单。

## 失败行为

- 表单：不支持的动作不出现；已有的原样保留，页面提示先改掉或更新内核，JSON 原文不被改写。要能力的设置（引导 DNS）没写时不出现，写了的照样列出，框下标红说内核不认它，清空就是不写；要能力的开关（只回答本地网络的查询）没写时不出现，写了的照样列出、关掉就是不写这一项，关完这一行跟着收起——开关行不摆红字：保存时页面先预检、在记下新版本之前就挡下（内核没连上而延后保存时才会先记一版、到应用时标成失败），恢复历史版本时在应用前挡下并标成失败，切换内核版本时在停服务和换二进制之前挡下；只改默认值和含义的（`serve_stale_ttl_reset`）照内核的能力换名字、说明和默认值。KixDNS 没报能力时不按能力说。
- 预验证、保存或恢复不兼容配置：返回 `422 unsupported_config_fields`，缺的几项按注册表的顺序一次说全，每项一句出路。
- 安装或切换到不兼容版本：在停止服务和替换二进制之前返回相同错误。
- 缺少或无法读取能力声明：保守视为不支持，不静默删除字段。

KixDNS 自身的 `/v1/config/validate` 仍是能力检查后的最终编译校验。能力契约负责阻止旧版 Serde 静默忽略普通未知字段，不能替代 KixDNS 对枚举、类型和跨字段约束的验证。

## 新增字段

1. 在 fork 上实现新字段（按给上游提 PR 的标准），在 `panel/capabilities.json` 增加稳定的 `config_<功能>_vN` 名称，并让 health 返回同名能力。
2. 发布新的日期版本；清单和内核包都会带上新能力。
3. 在 `config_capabilities.rs` 的集中注册表 `REQUIREMENTS` 里加一项：能力，和一个认出配置用到它管的写法、给出一句出路的函数；新增的是动作时按动作 `type` 检查。只改默认值或含义、新旧内核都能跑同一份配置的能力不进这张表，只给表单用。
4. 在前端字段 schema 中声明 `requiresCapability`；仅在确有旧运行时等价信号时设置 `legacyCapabilities`。
5. 补充后端拒绝/接受测试、前端隐藏/只读测试及增强运行契约测试。
6. 已发布的版本和已安装的二进制保持原身份。

同一能力语义不变时可以被后续版本继续声明；语义或配置结构不兼容时新增能力版本，不复用旧名称。
