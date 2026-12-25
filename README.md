# DBStride

DBStride 是一个 MySQL 和 Redis 终端客户端。可以在终端里管理连接、执行 SQL 或 Redis 命令、分页查看结果，还能直接修改符合条件的 MySQL 单元格。Redis 支持单机和集群。

## 下载并运行

从 [GitHub Releases](https://github.com/duwei0227/dbstride/releases/latest) 下载 `dbstride`。发布文件适用于 **Linux x86-64**。下载后，在文件所在目录打开支持 UTF-8 的终端并运行以下命令。

```sh
chmod +x dbstride
./dbstride
```

## 第一次连接

1. 按 `F2` 打开「新建连接」，填写名称，再选择 MySQL 或 Redis。
2. MySQL 填写主机、端口、用户名和密码。默认端口是 `3306`，默认库可留空。Redis 单机填写主机、端口和需要的凭据，默认端口是 `6379`。Redis 集群选择「集群」，填写多个 `主机:端口` 种子节点，使用 DB 0。
3. 在表单中按 `F5` 测试，按 `F2` 保存。返回主界面后，点击左侧连接，或用方向键选中后按 `Enter`。侧栏会显示「已连接」「仅浏览」「仅执行」或「未连接」。若只剩一个会话在线，可用「重连 `F4`」恢复另一会话。
4. 按 `Tab` 切到编辑器。MySQL 可输入 `SHOW DATABASES;`，Redis 可输入 `PING`。按 `F5` 执行，在下方查看结果。

`F3` 编辑连接，`F12` 打开连接管理，可查看连接目标、数据库和读写模式，也可断开、重连、清除凭据或删除连接。有未完成的事务或结果集修改时，断开前会提示影响。

退出时会关闭所有连接。有操作正在执行或事务尚未提交时，`F10` 会先确认。若在写操作期间关闭终端或退出，请先核对数据库中的结果再重试。

## MySQL 查询与表格浏览

- **执行 SQL**　编辑器顶部显示执行目标。主按钮显示「执行脚本 `F5`」，选中文字后会显示「执行选区 `F5`」。「执行当前语句 `Shift+F5`」只执行光标所在的语句。脚本识别英文和中文分号，各语句在同一会话中依次执行，遇到错误时停止。`Ctrl+Space` 打开补全。
- **查看表和结果**　侧栏按「连接 → Schema → 表」显示。对象树、表结构和表预览使用独立的浏览会话。展开 Schema 后选择表或视图即可预览，按 `F8` 查看字段和索引。表预览支持按单列整数主键翻页。结果集的修改通过编辑器会话保存和提交。
- **行数上限**　普通 MySQL 查表 `SELECT` 缺少外层 `LIMIT` 时，DBStride 默认在发送给服务端的 SQL 中补上 `LIMIT 20`。按 `F6` 可选 20、50、100、200，供下次执行使用。显式写了 `LIMIT` 时按 SQL 中的值执行，锁定读、`SELECT INTO` 和写入语句按原文执行。
- **切换页签和翻页**　每条已执行的 SQL 对应一个结果页签，可以点击或用 `Ctrl+PgUp` / `Ctrl+PgDn` 切换。结果表格每页最多 20 条，按 `F9` 下一页、`Shift+F9` 上一页。普通无 `LIMIT` 的 MySQL 查询和表预览用 `COUNT(*)` 计算总页数，按页取数。需要固定查询结果的翻页顺序时，请在 SQL 中指定唯一的 `ORDER BY`。显式 `LIMIT` 的结果从缓存翻页。无法计算总页数时显示 `?`。
- **查看长值和宽表**　方向键移动单元格，`PgUp` / `PgDn` 在当前页内翻屏。宽表可拖动底部横向滚动条。选中截断的值按 `Enter` 查看全文，JSON 详情可切换格式化和原始内容。
- **结果摘要**　结果区上沿显示本页行数、查询耗时和已知的总行数。达到客户端默认上限或结果被截断时，会显示对应提示。
- **取消与超时**　点击「取消执行」或按 `Esc` 时，DBStride 会请求 MySQL 取消当前语句。自动超时使用同一流程。默认等待 30 秒，按 `F7` 可切换为 1、5、30、60、120 或 300 秒。MySQL 每条语句单独计时，结果持续返回时会刷新等待时间。确认原执行会话可用后继续使用。无法安全恢复时，只关闭执行会话，可按 `F4` 重连，左侧浏览连接仍可用。涉及写入或提交时，重试前先核对执行结果。

## 修改 MySQL 数据

可写连接中的 InnoDB 表预览和包含完整主键的简单单表 `SELECT` 支持单元格编辑。

1. 选中单元格后按 `E` 或双击。完整显示的单行值在格内编辑，截断或多行值在弹窗中编辑。
2. 行内按 `Enter`，弹窗按 `Ctrl+S` 暂存。琥珀色的 `*` 标记尚未保存或提交的值。
3. 在结果状态栏查看改动、保存或放弃。保存前可核对原值和新值，遇到并发修改时会保留草稿并显示冲突。
4. MySQL 新连接默认关闭自动提交。保存后显示「待提交」，可用状态栏的「提交」或「回滚」结束当前事务。提交会包含同一会话中的其他待提交写入。

通过编辑器右上角的选项或 `Ctrl+T` 切换自动提交。已有事务时，开启前会提示确认提交。MySQL 的 DDL 隐式提交及非事务表写入遵循服务器规则。

编辑 JSON 时可切换格式化和原文。可空字段可通过「NULL」按钮写入 SQL `NULL`，文本字段留空则表示空字符串。

## Redis 命令与键浏览

- 在编辑器中输入命令，按 `F5` 执行光标所在行或选区，按 `Ctrl+Space` 获取命令、参数和键补全。
- 按 `Ctrl+L` 输入键前缀，浏览匹配的键、类型和 TTL。按 `F9` 继续扫描。
- 集群结果会显示键所在节点。跨槽命令会返回 Redis 错误。扫描期间若有键被添加或删除，浏览结果可能重复或遗漏。

## 使用配置文件

默认配置在系统用户配置目录的 `dbstride/connections.toml` 中。Linux 通常是 `~/.config/dbstride/connections.toml`。用 `--config` 可以指定读写的文件，用 `--connection` 可以在启动时连接已保存的配置。

```sh
./dbstride --config ./connections.toml
./dbstride --config ./connections.toml --connection local-mysql
```

`connections.toml` 示例，可按需保留对应的连接。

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

`password_env` 填环境变量的名称。在连接表单输入密码后，默认只保留在本次会话。开启「保存密码」会把密码以明文写入配置文件的 `password` 字段。DBStride 在 Linux 和 macOS 上保存时将文件权限设为 `0600`。

旧版的系统凭据引用仍可读取。需要改为明文保存时，在连接表单中重新输入密码并保存。原系统凭据可在系统的密码管理工具中清除。

启用 TLS 时会校验证书与主机名，可用 `ca_file` 指定自定义 CA。启用「客户端只读」会拦截写入，数据库的实际权限由服务端账号决定。

## 界面快捷键

拖动 SQL 编辑器下边框中央带有 `[=]` 的分割线，可以调整编辑器和结果区的高度。操作旁标有对应的快捷键，按 `F1` 可查看完整列表。

| 快捷键 | 操作 |
| --- | --- |
| `F1` | 查看完整快捷键 |
| `Tab` / `Shift+Tab` | 在侧栏、编辑器和结果区之间切换 |
| `Ctrl+B` | 展开或折叠侧栏 |
| `F11` | 刷新 MySQL 对象树 |
| `F10` | 退出 |

用 `./dbstride --help` 查看命令行参数。
