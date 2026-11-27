# 敏感信息审计（发布前）

`scan-secrets.ps1` 扫描课堂库的日志、SQLite 数据库和前端构建产物，找出不该出现在这些位置的云端凭据与个人信息。对应 AGENTS.md §2/§8：API Key 走 Windows 凭据管理器，**不得**出现在源码、SQLite 明文、日志、前端构建产物。

## 用法

```powershell
# 课堂库路径由 location.json / CLASSROOM_DATA 解析，不要写死盘符
$lib = if ($env:CLASSROOM_DATA) { $env:CLASSROOM_DATA } else { '<location.json 里的 data_root>' }

pwsh -File scripts/audit/scan-secrets.ps1 -Root $lib
pwsh -File scripts/audit/scan-secrets.ps1 -Root $lib -DistPath apps/desktop/dist
pwsh -File scripts/audit/scan-secrets.ps1 -Root $lib -DistPath apps/desktop/dist -Names 张三,李四
pwsh -File scripts/audit/scan-secrets.ps1 -Root $lib -Baseline scripts/audit/known-hits.txt
```

无参数运行会打印用法并以 **2** 退出，可直接放在 CI 的「参数校验」步骤里。

| 参数 | 说明 |
|---|---|
| `-Root` | 必填。课堂库目录，扫描 `logs/*.jsonl` 与 `database/classroom.db` |
| `-DistPath` | 可选。前端产物目录，递归扫描文本类文件（`.js .mjs .cjs .css .html .json .map .svg .xml .txt .ts .tsx .jsx .vue`） |
| `-Names` | 可选。额外要查的人名，逗号分隔或空格分隔均可 |
| `-Baseline` | 可选。已知无害命中清单，见下 |

## 检测项

| 规则 | 正则 | 输出脱敏 |
|---|---|---|
| OpenAI / DeepSeek 令牌 | `sk-[A-Za-z0-9_-]{20,}` | `sk-***3456（长度 N）` |
| GitHub 令牌 | `gh[pousr]_[A-Za-z0-9]{30,}` | `ghp***6789（长度 N）` |
| GitHub 细粒度令牌 | `github_pat_[A-Za-z0-9_]{25,}` | `git***stuv（长度 N）` |
| AWS Access Key Id | `AKIA[0-9A-Z]{16}` | `AKI***MNOP（长度 N）` |
| Google API Key | `AIza[0-9A-Za-z_-]{35}` | `AIz***stuv（长度 N）` |
| Bearer 头 | `(?i)Authorization["']?\s*:\s*["']?Bearer\s+([A-Za-z0-9_\-\.~\+/]{8,}={0,2})` | `Bearer ***` |
| Windows 用户路径 | `(?i)\b[A-Za-z]:\\{1,2}Users\\{1,2}([^\\\s"',;:*?<>\|%{}$]+)` | `C:\Users\***` |
| 人名（`-Names`） | 给定字符串逐个 `[regex]::Escape` 后做交替匹配 | `张***` |

`%USERNAME%`、`<user>`、`{user}`、`$env:...`、`C:\Users\...` 这类结构占位符不会命中。同一片段只报一次：`Bearer` 里嵌的 `sk-` 由 Bearer 规则负责。

## 输出

```
[扫描] 课堂库：<路径>
[命中] logs/2026-11-27.jsonl:42  sk-***3456（长度 35）
[命中] database/classroom.db:偏移 12180  AKI***MNOP（长度 20）
[命中] dist/assets/index-abc123.js:1 列 449  Bearer ***
[干净] logs/*.jsonl（12 个文件）
[基线] logs/2026-11-27.jsonl:7  Bearer ***（已按基线忽略）
[注意] <提示，如数据库不存在、命中过多被截断>
[结论] 发现 6 处敏感信息（另有 0 处已按基线忽略），退出码 1
```

- 日志与产物给 **行号**；超过 500 字符的单行（minified bundle）额外给 **列**。
- 数据库给 **字节偏移**（Latin1 解码保 1 字节 = 1 字符，偏移与文件字节一一对应），可直接 `dd`/`Get-Content -Encoding Byte` 复核。
- `[命中]` 是问题，`[基线]` 是按清单忽略的已知项，`[干净]` 是扫描过且无命中的分组。

退出码：有未忽略命中 **1**，无命中 **0**，参数/路径错误 **2**。

## 基线清单

每行 `<路径通配符> <脱敏片段>`，`#` 开头为注释。脱敏片段直接抄报告里 `[命中]` 后面那串；第二个字段写 `*` 表示该路径下全部命中都忽略。

```
# 合成测试样本里故意埋的假 key
tests/fixtures/*  sk-***3456
logs/*.jsonl  Bearer ***
database/*  *
```

路径相对 `-Root`，分隔符统一 `/`；`-DistPath` 下的文件以 `dist/` 开头。基线只影响退出码与显示，不改变扫描范围。

## 已知局限

1. **数据库按二进制扫描，不解析 SQLite 结构**：定位到字节偏移，无法给出表名/行号；若 key 被分页、压缩或跨越 B-tree 页边界，会漏报。数据库体积上限 256 MB（超出只扫前缀并给 `[注意]`）。
2. **误报率低但非零**：令牌类规则要求固定前缀 + 足够长度 + 限定字符集，5 MB 纯随机二进制实测 0 命中；但若某字段恰好长成 `AKIA` + 16 位大写字母（如编号、哈希片段），会报为命中，用 `-Baseline` 消掉即可。二进制扫描不做编码判断，UTF-16 文本（如注册表导出）可能因字符间 `\0` 而漏报。
3. **路径规则只认 `C:\Users\<名>`（含 JSON 转义 `C:\\Users\\`）**：其他盘符/`D:\Users\`、`\\server\share`、`/home/<user>` 不在检出范围；用户名是 1 个字符或纯占位符式（`...`、`*`）时跳过。
4. **人名是字面量匹配**：只查 `-Names` 明确给出的写法，不做拼音、简繁、变形或上下文判断；短名（2 字以内）在高频日志里可能大量命中，脚本按文件截断到前 200 条并给 `[注意]`。
5. **单文件命中上限 200 条**，超出后停止收集并以 `[注意]` 说明，需要全量时按文件分批跑。
6. 只扫 `logs/*.jsonl`（不含其他扩展名）、`database/classroom.db` 单一文件、`-DistPath` 下的文本类扩展名；`dist` 里的 `.woff2/.png/.wasm` 等二进制不扫。
7. 不判断凭据是否仍有效，也不读取 Windows 凭据管理器——本脚本只做「不该出现在这里」的静态检查。
