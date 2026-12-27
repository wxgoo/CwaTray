# CWA Tray（Calibre-Web-Automated 托盘助手）

Windows 原生托盘程序：开机自启动 Docker 中的 Calibre-Web-Automated，服务就绪后驻留系统托盘。

## 功能
- 启动时自动检测 Docker 守护进程，未运行则拉起 Docker Desktop 并等待就绪
- 自动执行 `docker compose up -d`（默认管理目录 `D:\图书工具集\cwa`，可用 `--dir` 覆盖）
- 托盘图标三色状态：绿 = 服务可访问，黄 = 启动中，红 = 已停止
- 右键菜单：打开 CWA 网页 / 启动 / 停止 / 重启服务 / **开机自启**（HKCU Run 键，可勾选）/ 退出
- 单实例锁；退出助手不停止服务；日志写入 `cwa\tray-logs\cwa-tray.log`

## 构建
```bash
cargo build --release
```

纯 Rust（tray-icon + winreg + windows-sys），无任何 bat/ps 脚本。
