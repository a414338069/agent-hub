# UPGRADE-BENCHMARK-AFTER：升级后性能回归与 EXPLAIN QUERY PLAN 对比

> 需求单：`REQ-UPGRADE-01` · 工作包：`WP-UPG-05` · 实测日期：2026-12-27（Asia/Shanghai）  
> 被测代码：集成分支 `hub/REQ-UPGRADE-01` 基线 `383a5ce` + `WP-UPG-05` 本工作包改动（含 WP-UPG-01～04 已合入成果）。  
> 结论先行：**A6 通过**。`GET /api/work-packages` 从基线 `232 RPS / P99 157 ms` 提升到 **`3,493.5 RPS / P99 14.08 ms`（15.1×）**；单请求 SQL 从 `331` 条降到 `2` 条；`GET /api/decisions` 从 `51` 条降到 `1` 条；决策列表四种过滤的 `EXPLAIN QUERY PLAN` 全部走索引 `SEARCH`，无 `SCAN decisions` 表扫描、无 `TEMP B-TREE FOR GROUP BY`。未运行 `scripts/package-desktop.ps1`，未覆盖运行中的程序目录，也未修改 Git 引擎。

## 1. 口径与复现环境

| 项目 | 说明 |
|---|---|
| 升级前基线 | `report-perf.md` 的 B1–B6 全量基准与 27 条 `EXPLAIN QUERY PLAN`，本文只引用 [UPGRADE-TECH-PLAN.md](./UPGRADE-TECH-PLAN.md) §一.B 明确摘录的数字（含 `232 RPS / P99 157 ms / 331 查询 / 51 查询 / +2,303.9 ms / ~3,970 ms / approve 2,385 ms / 3,100 条 1.35 MB / 87.7% / 326.1 KB / 4.47× / 4.90×`）。本次未重跑旧版代码，基线未列出的指标记 `—`，不补造数字。 |
| 升级后实测 | 本工作树新增 `tests/upg05_bench.rs`，`release` 构建，`cargo test --release --test upg05_bench -- --ignored --nocapture --test-threads=1`；`BENCH_CONCURRENCY=16`、`BENCH_SECONDS=4`、每端点 50 次 warmup、`Accept-Encoding: identity`。 |
| 数据夹具 | `10` 需求单 / `150` 工作包 / `3,000` 时间轴事件 / `50` 裁决单（25 `OPEN` + 25 `RESOLVED`），与 B 节基准同形。工作包按 10 个需求单各 15 个、链式依赖；`submission_received` 占新插入事件的 5/8 并带真实交工单字段。 |
| 主机与构建 | Windows 11 家庭版 `10.0.26300`；Intel Core Ultra 5 338H（12 逻辑核）；约 31.5 GiB 内存；`rustc/cargo 1.100.1`；`[profile.release]` thin LTO + `codegen-units = 1` + `strip`。 |
| 压测方式 | 闭环 HTTP 压测客户端与服务端在同一主机、同一测试进程（共享 CPU 与 Tokio 运行时）；失败请求为 0，断言每个响应 `200 OK`。绝对值随机器与负载变化；查询条数与执行计划是确定性的验收项。 |

复现命令见 §5。相同口径多次运行观测到 `3,298–3,493.5 RPS`，下表取最后一次规范运行（`worker_threads = 8`、并发 16）的数值。

## 2. A6 核心对比

| 指标 | 升级前（基线） | 升级后（实测） | 变化与判定 |
|---|---:|---:|---|
| `GET /api/work-packages` 吞吐 | `232 RPS` | **`3,493.5 RPS`**（4.008 s 完成 14,003 次） | **15.1×**；超过蓝图 A6「≥ 8–10×」 |
| `GET /api/work-packages` P99 | `157 ms` | **`14.08 ms`**（P50 `4.11 ms` / P95 `8.58 ms`） | 约为基线的 **1/11.1** |
| 单次 `GET /api/work-packages` SQL 查询数 | `331` 条（N+1 墙） | **`2` 条**（工作包批量 + 依赖批量） | −99.4%；满足 ≤ 2 |
| 单次 `GET /api/decisions` SQL 查询数 | `51` 条 | **`1` 条** | −98.0%；满足 = 1 |
| 决策列表 `EXPLAIN QUERY PLAN` | 原报告 27 条计划中存在 `SCAN decisions` / `TEMP B-TREE FOR GROUP BY` | 4 种过滤全部 `SEARCH decisions USING ... INDEX`；被检计划无 `TEMP B-TREE FOR GROUP BY` | ✅（明细见 §3） |
| 与技术方案 B-03 的 `3,500 RPS` 延伸目标 | `232 RPS` | `3,493.5 RPS`（`15.06×`） | 差 `6.5 RPS`（0.2%），处于多次运行波动区间；蓝图 A6 的 ≥ 8–10× 已通过 |

补充接口实测（原报告摘要未列这两个接口的 RPS，仅列升级后数值，不计算倍率、不作为 A6 判据）：

| 接口 | 升级后吞吐 | P50 / P95 / P99 | 平均响应体 |
|---|---:|---:|---:|
| `GET /api/decisions`（50 条裁决） | `6,559.1 RPS` | `1.93 / 4.93 / 10.59 ms` | `51,185 B` |
| `GET /api/status`（含新增 `architect_review_count` 统计） | `11,985.8 RPS` | `0.98 / 3.46 / 5.18 ms` | `427 B` |
| `GET /api/work-packages`（150 个工作包） | `3,493.5 RPS` | `4.11 / 8.58 / 14.08 ms` | `83,417 B` |

> 查询条数由既有单元测试 `batch_loaders_and_decision_filter_use_expected_query_counts` 用 SQLite `trace_v2` 对真实 `SELECT` 计数断言（`src/hub/mod.rs` 内）；本次 `cargo test` 实跑通过。`GET /api/work-packages` 的两条 SQL 是一条 150 行工作包批量查询加一条依赖批量查询，响应体均值 `83,417 B` 与实测吞吐相乘约 `291 MB/s`，已是同进程负载机下的主要瓶颈（JSON 序列化与回环传输），不是 SQLite 查询次数瓶颈。

## 3. EXPLAIN QUERY PLAN 实测与验证

命令：`cargo test --test upg05_bench explain_query_plans -- --nocapture`（约 0.2 s）以及 `cargo test --release --test upg05_bench -- --ignored --nocapture --test-threads=1` 内同一组断言。两者均在 10/150/3000/50 夹具上执行真实 SQLite `EXPLAIN QUERY PLAN`：

| 路径 / SQL 用途 | 实测计划（`EXPLAIN QUERY PLAN` detail） | 判定 |
|---|---|---|
| `GET /api/decisions` — 无过滤（`WHERE id > 0 ORDER BY id`） | `SEARCH decisions USING INTEGER PRIMARY KEY (rowid>?)` | 主键范围，非表扫描 |
| `GET /api/decisions?status=OPEN` | `SEARCH decisions USING INDEX idx_decisions_status (status=?)` | 走新索引 |
| `GET /api/decisions?work_package=1` | `SEARCH decisions USING INDEX idx_decisions_work_package (work_package_id=?)` | 走索引 |
| `GET /api/decisions?work_package=1&status=OPEN` | `SEARCH decisions USING INDEX idx_decisions_one_open_per_work_package (work_package_id=?)` | 走部分唯一索引，无临时排序 |
| `GET /api/status` — 裁决按状态计数 | `SCAN decisions USING COVERING INDEX idx_decisions_status` | 覆盖索引只读索引、不回表；`GROUP BY` 无 `TEMP B-TREE FOR GROUP BY` |
| `GET /api/status` — 工作包按状态计数 | `SCAN work_packages USING COVERING INDEX idx_work_packages_status` | 覆盖索引；无临时分组 B-tree |
| `GET /api/status` — `architect_review_count` | `SCAN timeline_events` | 3,000 事件全表计数（新增字段；`/api/status` 仍约 1.2 万 RPS） |
| `GET /api/work-packages` — 工作包批量 | `SCAN work_packages` | 单条全表顺序读 150 行，无 N+1 |
| `GET /api/work-packages` — 依赖批量 | `SCAN edge USING COVERING INDEX sqlite_autoindex_work_package_deps_1` → `SEARCH dep USING INTEGER PRIMARY KEY (rowid=?)` → `USE TEMP B-TREE FOR LAST TERM OF ORDER BY` | 一条批量查询；临时 B-tree 仅用于依赖 `ORDER BY` 的末列排序，**不是** `GROUP BY` |
| `GET /api/work-packages/:id/timeline` — 最新一页 | `SEARCH timeline_events USING INDEX idx_timeline_events_work_package (work_package_id=?)` | 走索引 |
| `GET /api/events` — 无游标最新 50 条回放 | `SCAN timeline_events` | 按主键倒序取 50 条（见 §4 载荷实测） |
| `GET /api/initiatives` — 列表 | `SCAN initiatives` | 10 条小表全读，且默认不再返回蓝图正文 |

验收断言（`explain_query_plans_use_indexes_without_decisions_scan_or_temp_group_by`）：

- `GET /api/decisions*` 四种过滤的计划均不含 `SCAN decisions`，且必须命中 `idx_decisions_status`、`idx_decisions_work_package`、`idx_decisions_one_open_per_work_package` 或整数主键之一；
- 所有被检计划均不含 `TEMP B-TREE FOR GROUP BY`；
- 其他查询若出现 `SCAN decisions`，只允许是 `USING COVERING INDEX` 的 `/api/status` 聚合，不得出现非覆盖索引表扫描。

结论：A6 的「≤ 2 条 SQL / 1 条 SQL / EXPLAIN 无 `SCAN decisions` 与 `TEMP B-TREE FOR GROUP BY`」全部满足。

## 4. 其余性能回归点（可实测部分）

| 项 | 升级前（基线摘录） | 升级后（本次实测） | 说明 |
|---|---|---|---|
| B-01 慢门禁期间无关包 `claim` | 被全局 `git_permit` 阻塞，**`+2,303.9 ms`（3.51×）** | 4 s `verify_cmd` 运行期间，另一工作包 `claim` 全过程 **`694.46 ms`** 完成并进入 `IN_DEV` | 端到端包含真实建 worktree 的 Git 子进程；关键是未等待门禁结束，4 s 门禁仍在跑；回归测试 `slow_verify_releases_repo_lock_so_another_package_can_claim` 断言 2.5 s 上限并通过。 |
| B-02 审阅通过 `approve` 墙钟 | 原报告 `approve 2,385 ms`（纯生命周期合计约 `~3,970 ms`） | 首包 **`1,019.59 ms`**，同仓库热包 **`1,036.00 ms`** | HTTP → 状态机 → SQLite → Git 合并/清理的端到端耗时，已下降约 57%。口径不同于原报告的纯 Git 子进程开销，**不能**据此直接判定 A7 的「纯 Git ≤ 600 ms」达标；本工作包不改 Git 引擎。 |
| B-05 无游标 `GET /api/events` | 倾倒 `3,100` 条 = **`1.35 MB`** | 默认回放 **`50` 条 / `71,323 B`**；显式 `?after_id=0` 全量 `3,000` 条 / `4,035,316 B` | 默认回放被限制为最新 50 条（事件数约为全量的 1/60）；本夹具的 `submission_received` 载荷比原报告更重，故全量字节更大，仅比较默认封顶行为与默认占全量比例 `1.8%`。 |
| B-05 `GET /api/initiatives` 默认载荷 | `blueprint_markdown` 占响应 **`87.7%`** | 默认 **`3,382 B`**；`?include=blueprint` **`87,082 B`**；省略 **`83,700 B`（−96.1%）** | 默认响应不含 `blueprint_markdown` 键；显式 `include=blueprint` 或 `GET /api/initiatives/:id` 仍可取全文。本夹具蓝图约 6 KB/单，占比高于基线。 |
| B-06 静态资源传输 | `326.1 KB` 未压缩，无 `gzip`/`br`/ETag | 当前资源集合计 identity `415,669 B`、`gzip` **`92,019 B`（4.52×）**、`br` **`94,285 B`（4.41×）** | 路由含 `/`、`/panel` 与 `web/assets` 全部文件，按 `Accept-Encoding` 协商；`gzip`/`br` 预压缩、`ETag`、`If-None-Match → 304` 由既有 `static_assets_precompress_with_sha256_etag_and_304` 测试覆盖。资源总量因 WP-UPG-03 视觉升级而变大，故只对比压缩能力不比较原始总字节。 |

> 口径限制：B-04（浏览器端 SSE 突发 REST 次数）与 B-07（桌面端 RAM 等）没有本次可复现的机器自动测量数据，未列入本表；它们分别由 WP-UPG-03 / WP-UPG-04 的测试与代码交付，不在 WP-UPG-05 的测试夹具内重跑。A7 的纯 Git 开销 ≤ 600 ms 亦需专门插桩子进程计数，本报告的 `approve` 墙钟不是该口径。

## 5. 复现与回归命令

```powershell
# 1) 确定性查询计划断言（debug 即可，约 0.2 s）
cargo test --test upg05_bench explain_query_plans -- --nocapture

# 2) 升级后 release 基准（吞吐 + 载荷 + EXPLAIN + Git 热路径）
$env:BENCH_CONCURRENCY = '16'
$env:BENCH_SECONDS = '4'
cargo test --release --test upg05_bench -- --ignored --nocapture --test-threads=1

# 3) 工作包验收命令
cargo test
node --test dsh-hub-bridge/test/*.test.js
```

最后一次规范运行（2026-12-27）输出摘要：

```text
BENCH dataset initiatives=10 work_packages=150 timeline_events=3000 decisions=50
BENCH settings concurrency=16 duration_s=4 warmup=50 identity_encoding
BENCH GET /api/work-packages requests=14003 elapsed_s=4.008 rps=3493.5 p50_ms=4.11 p95_ms=8.58 p99_ms=14.08 avg_bytes=83417
BENCH GET /api/decisions requests=26239 elapsed_s=4.000 rps=6559.1 p50_ms=1.93 p95_ms=4.93 p99_ms=10.59 avg_bytes=51185
BENCH GET /api/status requests=47967 elapsed_s=4.002 rps=11985.8 p50_ms=0.98 p95_ms=3.46 p99_ms=5.18 avg_bytes=427
PAYLOAD GET /api/initiatives default_bytes=3382 include_blueprint_bytes=87082 omitted_bytes=83700 reduction_pct=96.1
SSE GET /api/events no_cursor events=50 bytes=71323; explicit after_id=0 events=3000 bytes=4035316; default_is_pct=1.8
STATIC totals identity_bytes=415669 gzip_bytes=92019 br_bytes=94285 gzip_ratio=4.52 br_ratio=4.41
GIT claim_during_4s_verify_ms=694.46
GIT approve_wall_ms=1019.59
GIT approve_warm_wall_ms=1036.00
```

## 6. 回归结论

- **A6：通过。** 3,493.5 RPS 对基线 232 RPS 为 15.1×（≥ 8–10×）；`work-packages` 2 条 SQL、`decisions` 1 条 SQL；决策列表计划全部走索引且无临时分组 B-tree。
- **A8 可验证部分：通过。** 无游标 SSE 回放封顶 50 条（`1.8%` 全量字节）；`initiatives` 默认省略蓝图字段（本夹具省 96.1%）；静态资源 `gzip`/`br` 生效（4.52× / 4.41×）；既有测试覆盖 `ETag/304` 与前端去风暴。
- **未在本报告下结论的项：** 纯 Git 子进程开销 ≤ 600 ms 的 A7 口径、B-04/B-07 的浏览器与桌面内存指标——它们不属于 WP-UPG-05 的验收命令与本夹具，需按对应工作包证据审阅。
