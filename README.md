# peel

极简右键解压工具。Windows 安装包，无广告、无更新弹窗、无后台进程。

![icon](assets/peel.png)

## 功能

- 右键 **.zip / .7z / .rar** 文件 → **解压到同名文件夹**（`movie.rar` → `movie/`）
- 右键**文件夹** → **压缩到同名zip** → 递归打包全部子目录和文件到同级 `folder.zip`
  - **递归打包时跳过所有 `.zip` 文件**（任意层级）：产物绝不包含压缩包，避免自包含与重复打包
  - 目标 zip 已存在自动加编号（`project.zip` → `project (2).zip`），绝不覆盖
- **绝不覆盖**：目标目录已存在时自动加编号（`movie/` → `movie (2)/` → `movie (3)/`…）；
  特意不提供"解压到当前位置"——一次误点就可能污染当前目录，这个风险不值得省一次点击
- 加密压缩包（zip AES/ZipCrypto、7z、rar 含加密文件头）：先查**密码字典**，全都解不开才提示输入
  - 输对的密码自动记进字典（`%APPDATA%\peel\passwords.txt`，明文、一行一个、越靠前越先试），下次同类包免输入
  - 命中后自动提到最前；字典可用 `peel dict` 维护（`list` / `add` / `remove` / `clear` / `path`）
- 解压进度条（总字节 / 已解压 / 剩余时间 / 当前文件）；三种格式都先读目录再解压，rar 也有真实总量
- 中文文件名兼容：老式 GBK 编码 zip 自动识别，不乱码
- 拒绝压缩包内路径穿越（`../`）写入
- **智能 git 仓库**：压缩完整 git 仓库时只打包 `.git`（工作区文件本就由 git 还原，包体极小）；
  解压只含 `.git` 的压缩包后自动执行 `git restore .` 还原工作区。git < 2.23 自动降级为
  `git checkout .`；未安装 git 则跳过还原（不影响解压，稍后手动 `git restore .` 即可）

## 密码字典

只记录**解压验证成功**的密码，不猜、不联网：

| 命令 | 作用 |
| --- | --- |
| `peel dict` / `peel dict list` | 按尝试优先级列出（第 1 条最先试） |
| `peel dict add <密码>` | 手动加入（已存在则提到最前） |
| `peel dict remove <密码>` | 删除某条 |
| `peel dict clear --yes` | 清空（必须带 `--yes`） |
| `peel dict path` | 显示字典文件位置 |

字典在 `%APPDATA%\peel\passwords.txt`，纯文本、无加密，最多保留 200 条；删除该文件即等于清空。

## 命令行

标准 clap CLI，可直接给脚本 / Python 调用：

```bash
peel <path>                # 裸路径智能默认：压缩包→解压到同名目录；目录→压缩成 zip
peel x <archive...>        # 解压到同名目录（zip/7z/rar）
peel c <folder...>         # 压缩成同名 .zip（-f zip 为默认格式）
peel dict list             # 密码字典维护
```

```python
subprocess.run(["peel", folder, "-f", "zip"], check=True)
```

## 安装

运行 [Release](https://github.com/ubearline/peel/releases) 里的 `peel-setup-x.y.z.exe`：
1. 默认安装到第二块固定硬盘的 `X:\app\peel`（无第二块盘则回落 `%ProgramFiles%\peel`），向导中可改
2. 注册右键菜单（仅 .zip/.7z/.rar 出现「解压到同名文件夹」）
3. 控制面板「卸载程序」可卸载，自动清理注册表

> 换版本后若图标显示异常，是 Windows 图标缓存所致：把 exe 复制到新目录查看，
> 或删除 `%localappdata%\IconCache.db` 与 `%localappdata%\Microsoft\Windows\Explorer\iconcache_*.db`
> 后重启资源管理器。

## 构建

主路径是 Windows 本机 MSVC 构建（RAR 支持链接 unrar 官方 C++ 源码，需 VS 生成工具）：

```powershell
cargo build --release
makensis -DVERSION=0.0.0-dev -DEXE=target\release\peel.exe installer.nsi   # 产出 peel-setup.exe
```

Linux 交叉编译仍可用，但除 `gcc-mingw-w64` 外还需 **`g++-mingw-w64-x86-64`**（unrar 是 C++）：

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
makensis -DVERSION=0.0.0-dev -DEXE=target/x86_64-pc-windows-gnu/release/peel.exe installer.nsi
```

图标重新生成：`python3 assets/gen_icon.py`（需 Pillow）。

## 发布

CI（GitHub Actions，`windows-latest`）由 tag 触发，tag 名以 `v` 开头或以数字开头均可：
`git tag v0.3.0` 或 `git tag 0.3.0`，然后 `git push origin <tag>`。
自动构建 Win64 安装包并挂到 Release。安装包版本由 tag 经 `-DVERSION` 注入 NSIS（前缀 `v` 会被去掉），
Cargo.toml 的版本号仅是开发字段（`x.y.z-dev`），与 tag 无约束，发版无需 bump。

## 开发

```bash
cargo build --release && ./target/release/peel foo.zip
```
