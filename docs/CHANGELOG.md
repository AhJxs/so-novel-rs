# Changelog

## [0.7.4] - 2026-12-09

### Added

- **本地日志文件**：日志同时写入 `~/.sonovel/logs/so-novel-rs.<date>.log`，按天滚动、保留 7 份；
  文件日志带线程 id、文件与行号。`LOG_FILE=0` 可关闭，`SO_NOVEL_LOG_DIR` 可改目录。
- **自更新完整性校验**：读取 GitHub release asset 的 `digest`，下载时流式计算 SHA-256，
  不匹配立即删除文件；发布流水线生成并上传 `SHA256SUMS`。
- **CI 加固**：新增 Windows 全目标编译检查，构建与测试统一 `--locked`。
- **依赖升级**：升级 `url`、`cookie`、`serde_json` 到修复版本。

### Fixed

- **章节下载数据完整性**：写盘失败改为上报 `ChapterFailed`，不再计入完成；每次下载使用独立运行目录，
  导出按本次 TOC 章节号过滤并对同章号去重，避免旧缓存、改标题或范围下载污染成品。
- **原子写**：去掉“先删后 rename”的窗口，失败时保留原文件；Unix 额外 fsync 父目录。
- **配置安全**：`config.toml` 解析失败先备份为 `config.toml.corrupt-*` 再回默认值，
  备份失败才进入只读模式，避免退出时用模板覆盖用户配置。
- **网络抓取**：检查 HTTP 状态码并限制正文/图片/JSON 响应体大小；修复“声明 UTF-8 实际 GBK”的乱码回退；
  取消操作立即返回 `Cancelled`，不再被当作可重试错误；分页增加 visited 防循环、多位页码与 `shtml` 识别。
- **正文清理**：`remove_tags` 改为 DOM detach 后序列化，正确处理无引号属性、实体与嵌套同名节点。
- **系统代理**：读取 `ProxyOverride` / `NO_PROXY`，始终绕过 `127.0.0.1`、`localhost` 与 `::1`；
  代理 URL 中的 userinfo 在日志与错误信息中脱敏。
- **更新失败提示**：更新检查、下载、安装失败不再把原始错误串渲染到设置页或 toast，改为固定短提示，
  详细错误仅写入日志，避免撑破 UI 组件。
- **Windows 日志乱码**：文件 layer 使用独立字段格式器，避免复用控制台 layer 的 ANSI span 字段缓存，
  日志文件不再出现 ESC 控制字符。
- **Windows 资源嵌入**：图标/清单嵌入失败改为构建失败，避免产出缺少清单的 exe。
