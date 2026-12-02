# DBStride

DBStride 是一个基于 Rust、clap 和 Ratatui 的 MySQL 与 Redis 终端客户端。Redis 支持单机和 Cluster。

## 运行

需要 Rust 1.89 或更高版本，以及支持 UTF-8 的交互式终端。在仓库目录执行：

```sh
cargo run --locked
cargo run --locked -- --config ./connections.toml --connection local-mysql
```

也可用 `cargo install --locked --path .` 安装命令。使用 `dbstride --help` 查看 CLI 参数。

按 `F2` 新建连接。点击「MySQL」或「Redis」可切换数据库类型，也可按 `Tab` 聚焦选项，再用方向键、空格或 `Enter` 切换。按 `F5` 测试，`F2` 保存，保存后按 `F4` 连接。编辑连接使用 `F3`，断开、重连、清除凭据和删除连接在 `F12` 菜单中。

## Linux x86-64 安装与构建

从 [GitHub Releases](https://github.com/duwei0227/dbstride/releases) 下载 `dbstride`。这是使用 musl 静态链接的 Linux x86-64 可执行文件，运行时无需系统 glibc。

```sh
chmod +x dbstride
./dbstride
```

GitHub Actions 在 Ubuntu 22.04 上构建。也可以在同一环境安装 Rust 1.89 或更新版本后，从源码构建。

```sh
sudo apt-get install build-essential pkg-config musl-tools
rustup target add x86_64-unknown-linux-musl
CC_x86_64_unknown_linux_musl=musl-gcc \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=gcc \
    cargo build --release --locked --target x86_64-unknown-linux-musl --bin dbstride
```

本地可执行文件位于 `target/x86_64-unknown-linux-musl/release/dbstride`。GitHub Actions 可手动触发 Linux 构建并下载产物。推送与 `Cargo.toml` 版本一致的 `vX.Y.Z` 标签会在测试通过后发布到 GitHub Releases。

## 连接配置

默认使用系统用户配置目录中的 `dbstride/connections.toml`，例如 Linux 的 `~/.config/dbstride/connections.toml`。指定 `--config` 时，该文件也是界面保存的目标。示例：

```toml
[[connections]]
name = "local-mysql"
driver = "mysql"
host = "127.0.0.1"
port = 3306
database = "app"
username = "app_user"
password_env = "DBSTRIDE_MYSQL_PASSWORD"

[[connections]]
name = "local-redis"
driver = "redis"
host = "127.0.0.1"
port = 6379
database = "0"

[[connections]]
name = "redis-cluster"
driver = "redis"
seeds = ["redis-1.example.test:6379", "redis-2.example.test:6379"]
database = "0"
username = "app"
password_env = "DBSTRIDE_REDIS_PASSWORD"
tls = true
read_only = true
```

可在表单直接输入密码。默认只在当前程序会话内保留。开启「保存密码」后，TOML 只保存凭据引用，密码交由 Windows Credential Manager、macOS Keychain 或 Linux Secret Service 管理。无可用的系统凭据服务时，可关闭保存密码，使用本次会话密码或配置 `password_env`。TLS 默认校验证书与主机名，可额外配置 `ca_file`。客户端只读会拦截写命令，数据库账号权限仍由服务端授权。

## 查询和浏览

- **MySQL** 展开库后选择表或视图即可预览。表结构弹窗按列展示字段属性和索引。具有单列整数主键的表支持上一页和下一页。切换数据预览和翻页会保留 SQL 草稿。
- **MySQL 事务** 新连接和重连时，编辑器右上角的「自动提交」默认不勾选。点击复选框或按 `Ctrl+T` 切换当前会话的设置。已有事务时，确认「提交并开启」才会提交。写入回执提供「提交」和「回滚」。MySQL 的 DDL 隐式提交及非事务表写入仍遵循服务器规则。
- **Redis** 用 `Ctrl+L` 按前缀浏览键、类型和 TTL，`F9` 继续扫描。集群按主节点扫描并显示节点，使用 DB 0，跨槽命令返回错误。扫描期间键空间变化可能造成重复或遗漏。
- **查询编辑器** 在 MySQL 中用 `F5` 执行脚本，选中 SQL 时执行选区。语句用英文或中文分号分隔，按顺序在同一连接中执行，遇到错误时停止。`Shift+F5` 执行光标所在的 SQL 语句。Redis 用 `F5` 执行当前命令或选区。用 `Ctrl+Space` 补全。
- **MySQL 结果页签** 每条已执行的语句都有一个结果页签。点击页签或按 `Ctrl+PgUp` / `Ctrl+PgDn` 切换。行数上限和超时分别应用到每条语句。
- **结果类型** 单列和多列数据用表格显示。单值结果用「字段／值」展示。空结果保留列名，错误摘要和写入回执显示在结果区正文。点击「错误详情」或在结果区按 `Ctrl+E` 查看原始信息。
- **单元格编辑** 可写连接中的 InnoDB 表预览和包含完整主键的简单单表 `SELECT` 支持编辑。选中单元格后按 `E` 或双击，完整显示的单行值可直接修改，截断或多行值打开编辑弹窗。行内编辑按 `Enter` 暂存，弹窗按 `Ctrl+S` 暂存。琥珀色 `*` 标记待保存或待提交的值。结果状态栏可查看改动、保存或放弃。保存遇到并发修改会提示冲突并保留草稿。自动提交关闭时，保存后还可提交或回滚当前事务。
- **结果表格** 默认每页 20 行，可用 `F6` 在 20、50、100、200 之间切换，应用到下次查询。MySQL 多页结果可点击「上一页」「下一页」或按 `Shift+F9` / `F9` 翻页。方向键移动单元格，`PgUp` / `PgDn` 翻屏，`Enter` 打开详情。宽表底部可点击或拖动横向滚动条。JSON 支持格式化、高亮和原文切换。
- **停止等待** 用 `Esc` 或编辑器右上的按钮。超时默认 5 秒，可用 `F7` 调整。停止等待或超时会断开当前会话并保留已收到的行。服务器是否已完成写入可能未知，重连开启新会话。
- **窗口和退出** 用 `Tab` 切换侧栏、编辑器和结果区，`Ctrl+B` 折叠或展开侧栏。按 `F1` 查看全部快捷键，`F10` 退出。

MySQL 表预览会发送带 `LIMIT` 的查询。普通 SQL 以原语义执行，客户端每次显示一页。多页结果暂存在匿名临时文件里，翻页时读取原查询结果，结果被替换或退出程序时释放缓存。大型 Redis 回复仍由服务端生成，键浏览可用前缀和游标分批读取。

## 验证

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

`tests/live.rs` 可连接本地一次性实例。MySQL 测试需要 `DBSTRIDE_TEST_MYSQL_PORT` 和 `DBSTRIDE_TEST_MYSQL_PASSWORD`，默认库和账号分别为 `app` 和 `root`。Redis 测试使用 `DBSTRIDE_TEST_REDIS_PORT` 或逗号分隔的 `DBSTRIDE_TEST_REDIS_SEEDS`。设置对应变量后，可运行 `cargo test --locked --test live mysql_live -- --ignored` 或 `cargo test --locked --test live redis_live -- --ignored`。
