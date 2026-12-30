# 息看（Xikan）

**Windows 局域网看屏 + 一键息屏一体工具**：Rust 实现，手机浏览器直接看电脑画面，默认只读，勾选“启用远控”后才模拟键鼠。息屏和看屏已整合到同一个程序 `xikan.exe`，右下角蓝色 **XK** 托盘图标，左键息屏/唤醒，右键菜单。

当前版本：**v4.6.5-xikan**

- 项目地址：<https://github.com/wang20181101/xikan>
- 安装包下载（Windows x64）：<https://github.com/wang20181101/xikan/releases/latest>（下载 `息看安装程序-v4.6.5.exe`，双击安装，向导里可沿用已有配置）

## 息屏前置：独立虚拟显示驱动

v4.5.2 起息屏不再依赖任何远程软件：把桌面拓扑切到一块独立虚拟显示器上，物理屏真正断开，唤醒再切回。

1. 装驱动（管理员）：从官方仓库 <https://github.com/VirtualDrivers/Virtual-Display-Driver> 取 `VirtualDisplayDriver-x64.Driver.Only.zip`，解压后执行 `pnputil /add-driver MttVDD.inf /install`，再添加 `Root\MttVDD` 设备（设备管理器「添加过时硬件」或 SetupAPI 脚本）。
2. 放配置：把仓库根目录的 `vdd_settings.xml` 复制到 `C:\VirtualDisplayDriver\`（12 档常见分辨率，含 1920×1200、2560×1440、3840×2160）。
3. 重启设备：`pnputil /restart-device "ROOT\VIRTUAL_DISPLAY_DRIVER\0000"`。

分辨率不写死：每次息屏前读取主屏真实尺寸，把虚拟屏设成同尺寸；主屏档位不在配置里时选不超过主屏的最大一档，换电脑换显示器都不用改代码。

## 启动与托盘

双击 `xikan.exe`（或桌面「息看」图标）不会弹网页：后台起服务、右下角出现蓝色 XK 图标，直接 `Ctrl+Alt+Q` 就能息屏。

- 左键单击 XK：息屏 / 唤醒切换
- 右键菜单：息屏 / 恢复屏幕 / 打开看屏页面 / 退出息看
- 要看屏页面时右键选「打开看屏页面」，或启动加 `--open`：`"%LOCALAPPDATA%\Xikan\xikan.exe" --open`
- 「退出息看」是真退出：先恢复屏幕，再移除托盘图标、释放 9000 端口、结束整个进程；退出后可随时重新双击启动
- 已经在运行时再双击，只打印一行提示就退出，不会重复弹网页，也不影响已运行的那份

## 设置界面（客户端式配置）

右键托盘 XK →「设置…」，或运行 `xikan.exe --settings`，打开原生设置窗口：纯 Win32 自绘，不弹网页、不依赖浏览器。配置保存在 `%LOCALAPPDATA%\Xikan\config.json`，左侧五页：

| 页 | 可配置项 |
|---|---|
| 常规 | 开机自动启动（写当前用户 Run 项）、双击图标时打开设置、打开配置与日志目录 |
| 息屏 | 快捷键（Ctrl / Alt / Shift / Win + 主键）、允许物理键鼠唤醒屏幕、**点亮屏幕后需要登录** |
| 看屏 | 画质档位（流畅 / 标准 / 高清）、允许局域网控制键鼠、服务端口 |
| 安全 | 影子会话自动登出、打开运行日志 |
| 关于 | 版本、服务地址、息屏原理、点亮行为说明 |

- **点亮屏幕后需要登录**默认不勾选：唤醒后直接回到桌面，与之前行为一致；勾选则唤醒时锁屏，需要输入 Windows 密码才能进桌面。
- 快捷键改完点「保存」立即生效（重新注册全局热键），不用重启；服务端口、画质档位、键鼠开关的改动会在底部状态行提示「重启息看后生效」。
- 保存结果显示在窗口底部状态行，不弹模态对话框；「取消」直接关闭窗口，不写入。

配置项（`config.json`）：

```json
{
  "autostart": false,
  "open_settings_on_launch": false,
  "port": 9000,
  "quality": 1,
  "allow_remote_input": false,
  "hotkey": { "ctrl": true, "alt": true, "shift": false, "win": false, "key": "Q" },
  "allow_physical_wake": true,
  "require_login_on_wake": false,
  "shadow_logoff": true
}
```

## 一键部署

把 `deploy.bat`、`deploy.ps1`、`xikan.exe`、`xikan.ico` 放在同一目录，双击 **`deploy.bat`** 即可（会自动请求管理员权限）：

```bat
deploy.bat
```

默认使用“标准”画质、端口 9000。也可以指定档位和端口：

```bat
deploy.bat smooth 9000
deploy.bat standard 9000
deploy.bat hd 9000
```

`deploy.bat` 会自动完成：

1. 复制 `xikan.exe`、`xikan.ico` 到 `%LOCALAPPDATA%\Xikan\`，固定使用 ASCII 文件名 `xikan.exe`，避免中文 exe 名导致计划任务乱码。
2. 只停止占用目标端口的旧 `xikan` 进程；若端口被其他程序占用则中止，不会误杀别的服务。
3. **清空所有旧 `xikan.exe` 入站防火墙规则**（尤其是残留的 Block 阻止规则，Block 会压过 Allow），只保留一条 `Xikan TCP 9000` 入站允许规则。
4. 注册当前用户登录自启计划任务 `XikanDaemon`（最高权限、交互桌面，可显示托盘）。
5. 创建桌面和开始菜单“息看”快捷方式。
6. 启动服务并校验 `/health`，打印版本、画质档位、访问地址、PID、内存工作集和防火墙状态。

> 首次运行如仍弹出 Windows 安全中心询问，请点“允许”，或重新运行一次 `deploy.bat` 清理阻止规则。

## 画质档位（手机页面自助切换）

页面顶部“画质”下拉可选三档，选择会保存在浏览器 `localStorage`，刷新页面自动恢复；同时只编码当前正在看的目标。

| 档位 | 分辨率 | JPEG 质量 | 采样 | 帧间隔/上限帧率 | 手机实测编码 | 典型 JPEG |
|---|---|---|---|---|---|---|
| 流畅 `smooth` | 960 宽 | 50 | 4:2:0 | 83 ms / 12 帧 | 约 6–9 ms | 约 48 KB |
| 标准 `standard`（默认） | 1440 宽 | 68 | 4:4:4 | 50 ms / 20 帧 | 约 20 ms | 约 145 KB |
| 高清 `hd` | 1920 宽 | 84 | 4:4:4 | 67 ms / 15 帧 | 约 27 ms | 约 384 KB |

- 想要文字更清楚选 **高清** 或 **标准**（两者 4:4:4，彩色字边缘不发虚）；流量小、老电脑或 GDI 回退机器选 **流畅**。
- 画质切换通过 `GET /quality?level=0|1|2`（也支持 `smooth|standard|hd`）即时生效，无需重启。
- 页面下方说明区已写明三档画质选择方式，以及“息屏后移动实体鼠标不会点亮屏幕”；需要点亮时左键单击电脑托盘 XK 图标。

## 实体鼠标与点亮屏幕

- 息屏后移动实体鼠标**不会**点亮屏幕，用于避免 USB 鼠标微小移动或抖动造成误唤醒。
- 需要点亮屏幕时，左键单击电脑托盘区的蓝色 **XK** 图标（息屏/唤醒切换），或在手机看屏页使用远控键鼠操作。
- 页面下方说明区与一键部署说明均已提示这一点，避免误以为息屏失灵。
- 页面每一轮修改版本号连续递增，不跳大版本。

## 切到后台再回来自动恢复

- 手机聊天或切换到其他应用再回到看屏页时，页面会自动重建 MJPEG 连接并恢复画面，不需要手动点“重连”。
- 浏览器后台挂起会暂停探测与推流，回到前台后立即重连；服务端帧龄显示 `--` 或没有有效帧龄时也会自动重连。
## 帧龄为什么能降

帧龄由“采集 → 缩放/JPEG 编码 → 帧间隔等待 → 推送 → 手机解码渲染”共同决定：

1. **帧间隔从 100 ms 降到 50 ms（标准档）**：20 帧/秒上限，等待时间减半。
2. **静态画面不再重复推送同一张 JPEG**：桌面没变化时只更新健康时间戳，不再每拍发送重复帧，手机端不会积压旧帧，下一帧变化能更快显示；每 2 秒保活一次。
3. **不再重算未变化区域**：DXGI 超时即认为桌面未变化，复用上一帧编码；只有画面变化才重新缩放+编码。
4. **标准/高清使用 4:4:4 采样**：同样清晰度下文字边缘更锐利，减少靠提高分辨率硬堆清晰度的负担。

本机（Windows 11，1920×1200 虚拟屏，12 线程整机口径）动画窗口实测：

| 档位 | 帧率 | 服务端帧龄中位/最大 | 整机 CPU（动画） | 工作集 |
|---|---|---|---|---|
| 流畅 | 11.7 帧/秒 | 29 ms / 76 ms | 约 1.27% | 约 66 MB |
| 标准 | 19.7 帧/秒 | 10 ms / 48 ms | 约 3.35% | 约 66 MB |
| 高清 | 15.0 帧/秒 | 55 ms / 58 ms | 约 3.61% | 约 66 MB |

DXGI GPU 抓屏耗时约 4–5 ms；空闲无人观看时按需休眠，不抓屏不编码。手机上看到的延迟还包含 Wi-Fi 传输和浏览器解码，页面顶部“帧龄”是服务端发布后的帧新鲜度。

## 不同 CPU / GPU 是否适用

适用，程序不绑定 CPU 或显卡型号：

- 抓屏优先使用 Windows 标准 **DXGI Desktop Duplication + D3D11**，Intel 核显、AMD、NVIDIA 均可；自动选择连接当前主屏的显卡适配器。
- 显卡驱动不支持 DXGI、虚拟显示器异常时，自动回退 **GDI BitBlt**（仍然是零拷贝 DIB），程序不会启动失败。
- JPEG 编码使用 CPU 的 `jpeg-encoder`（带 AVX2 指令运行时检测与回退），不需要 CUDA、独显或特定硬件编码器。
- 系统要求：Windows 10/11 x64。低配 CPU 或 GDI 回退机器建议用“流畅”档。
- 当前已在 Windows 11 + Virtual Display Driver 虚拟显示器（1920×1200）实测 DXGI 抓屏、息屏和看屏。

## 访问与接口

部署完成后打开：

- 本机：`http://127.0.0.1:9000/`
- 手机：`http://<电脑局域网IP>:9000/`（手机需连接与电脑同一 Wi-Fi）

| 接口 | 说明 |
|---|---|
| `/` | 手机看屏页（完整桌面/切换窗口/放大适应/画质/远控/声音） |
| `/health` | 健康状态、版本、档位、帧龄、抓屏/编码耗时、端口、URL |
| `/snapshot?target=screen` 或 `?h=0x...` | 单帧 JPEG 快照 |
| `/stream?target=screen` 或 `?h=0x...` | MJPEG 实时流；窗口句柄必须是当前可见窗口 |
| `/windows` | 当前可见窗口列表（过滤 cloaked 与受保护息屏窗口） |
| `/quality?level=0|1|2` | 切换画质档位 |
| `/control?on=0|1` | 启用/关闭模拟键鼠（默认关闭） |
| `/input` | 键鼠输入（必须已启用远控，且受保护窗口拒绝） |
| `/audio?seq=-1` | WASAPI 回环音频（16kHz 单声道 WAV） |

只允许私网/回环地址访问（`LAN only`）；屏幕外/隐藏/cloaked 窗口及息屏保护窗口不可见、不可控。

## 之前踩过的坑，一键部署已处理

| 坑 | 处理方式 |
|---|---|
| 中文 exe 名导致计划任务参数乱码 `鎭湅.exe`、`0x80070002` | 统一用 `xikan.exe`，快捷方式和任务只指向它 |
| 测试路径 `target\release\xikan.exe` 残留多次 Block 规则，压过 Allow 导致手机打不开 | 部署时清空所有 `xikan.exe` 旧入站规则，只建一条 `Xikan TCP 9000` Allow |
| 启动时弹 Windows 防火墙询问窗 | 先建 Allow 规则再启动服务；脚本以管理员权限运行 |
| 旧 `ScreenOffDaemon`/`ScreenOffAdminDaemon` 与新程序双托盘冲突 | 部署时自动停止并注销旧任务，息屏已整合进息看 |
| 端口被别的服务占用被误杀 | 只按目标端口 PID 停止 `xikan`，其他程序占用则中止并报错 |
| 缩放/编码后画面糊 | 提供三档画质，标准/高清 4:4:4；默认 1440 宽 20 帧 |
| 手机放大左右滑不到边 | 横向滚动容器 flex-start + margin auto，放大态固定宽度可滑到两边 |

## 从源码构建

```powershell
cd lan_viewer_rust
cargo build --release
```

产物为 `lan_viewer_rust\target\release\xikan.exe`。仓库根目录的 `deploy.ps1` 会优先找根目录或 `lan_viewer_rust\target\release\` 下的 `xikan.exe`。

打安装包需要 Inno Setup 6，在仓库根目录执行（`xikan-setup.iss` 期望 exe 在 `target\release\`、中文语言文件在同目录）：

```powershell
ISCC.exe xikan-setup.iss
```

产物为 `dist\息看安装程序-v4.6.5.exe`。

## 文件说明

| 文件 | 说明 |
|---|---|
| `deploy.bat` | 一键部署入口，双击即可 |
| `deploy.ps1` | 自动提权、安装、防火墙、计划任务、快捷方式、健康检查 |
| `lan_viewer_rust/` | Rust 源码（axum + tokio + DXGI/GDI + jpeg-encoder + WASAPI） |
| `lan_viewer_rust/src/main.rs` | HTTP 服务、按需采集、三档画质、MJPEG、快照、远控 |
| `lan_viewer_rust/src/index.html` | 手机看屏页 |
| `lan_viewer_rust/src/dxgi_capture.rs` | DXGI Desktop Duplication GPU 抓屏 |
| `lan_viewer_rust/src/screen_capture.rs` | DXGI → GDI 自动回退 |
| `lan_viewer_rust/src/screen_off.rs` | 息屏守护、托盘、独立虚拟屏拓扑切换、分辨率自适应、raw input、热键 |
| `lan_viewer_rust/src/win.rs` | 窗口枚举、cloaked 过滤、远控输入保护 |
| `lan_viewer_rust/assets/xikan.ico` | 蓝色 XK 图标 |
| `lan_viewer_rust/src/settings.rs` | 原生设置窗口（五页配置、DPI 缩放、窗口重开居中） |
| `lan_viewer_rust/src/vdd_edid.rs` | 按主屏 DPI 反算虚拟屏 EDID 物理尺寸，切屏前后缩放一致 |
| `lan_viewer_rust/build.rs` | 内嵌 ico 资源，任务栏与窗口图标不为空 |
| `xikan-setup.iss` | Inno Setup 安装程序脚本（中文向导、配置沿用、增量升级） |
| `ChineseSimplified.isl` | Inno Setup 简体中文语言文件，编译安装包时随 `xikan-setup.iss` 一起用 |
| `使用说明.txt` | 装机后随包附带的操作说明 |

## 版本记录

- **v4.6.5-xikan**：修复「设置窗口关掉后再也打不开」——程序已在运行时重复双击一律打开设置窗口，不再受 `open_settings_on_launch` 影响，并补托盘窗口类名兜底查找、重开时拉回当前主屏居中；修复「按了息屏屏幕不熄、刚熄又亮回来」——热键松键与鼠标微动等息屏瞬间残留输入会立刻点亮屏幕，新增 2.5 秒冷静期（`OFF_GRACE_MS`），raw input 与 `GetLastInputInfo` 轮询两条唤醒路径同时生效；修复静默升级会把 `config.json` 按默认值重写——配置沿用判定移到 `InitializeWizard` 末尾，静默安装同样保留原配置（实测 SHA256 装前装后一致）。
- **v4.6.4-xikan**：安装程序 `[Run]` 改为调用 `--vdd-align` 普通权限入口，由程序自我提权完成虚拟屏对齐（`PrivilegesRequired=lowest` 下直接调提权接口会静默失败且不留日志）；远程注入键鼠加时间戳抑制窗口，手机端操作不再点亮本机屏幕。
- **v4.6.3-xikan**：虚拟屏 EDID 的物理尺寸按主屏分辨率与缩放比例反算并写入 `user_edid.bin`，息屏切到虚拟屏后缩放比例与主屏一致，整块桌面不再被放大或缩小、设置窗口不变形；换显示器或换机器启动时自动重新对齐。
- **v4.5.5-xikan**：新增客户端式原生设置窗口（纯 Win32 自绘，不弹网页），五页：常规（开机自启、双击打开设置、打开目录）、息屏（快捷键可改并即时重注册、物理唤醒开关、**点亮屏幕后是否需要登录**，默认不需要、直接回桌面）、看屏（画质、键鼠控制、端口）、安全（影子会话登出、打开日志）、关于；配置落盘 `config.json`，旧配置文件缺字段自动补默认值；托盘右键新增「设置…」，已在运行时重复双击改为打开设置窗口；保存结果写底部状态行不弹模态框。
- **v4.5.3-xikan**：双击图标改为只出托盘、不再自动弹网页（看屏页用托盘菜单或 `--open`）；修复托盘「退出息看」只移除图标、进程与 9000 端口仍残留、导致再启动后 Ctrl+Alt+Q 失效的问题，改为先恢复屏幕再彻底退出；已在运行时重复双击改为静默提示，不再打开浏览器。

- **v4.5.2-xikan**：息屏彻底脱离网易 UU，改用独立 Virtual Display Driver + 系统标准显示拓扑切换，删除全部 UU 私有 IOCTL 与进程内存补丁（screen_off.rs 从 2265 行减到约 1700 行）；修复启动摘除虚拟屏后取到失效显示路径、导致息屏回滚「只抖一下」的问题；虚拟屏分辨率改为按主屏自适应并扩到 12 档；平时虚拟屏不占桌面，唤醒后自动退出；新增本机实测说明。

- **v4.5.1-xikan**：修复手机 Edge 与豆包聊天后从后台切回看屏页黑屏、帧龄显示 `--` 的问题；新增 `visibilitychange` / `pageshow` / 聚焦 / 联网恢复自动重连，并在无有效帧龄时也触发自动重连；页面下方说明与 README 同步更新。
- **v4.5.0-xikan**：新增流畅/标准/高清三档画质并支持页面选择持久化；标准档升级 1440 宽 / 质量 68 / 4:4:4 / 50 ms；静态画面停止重复推流并保留 2 秒保活，降低手机端帧龄和排队；新增 `deploy.bat` + `deploy.ps1` 一键部署并自动修复防火墙/旧任务/快捷方式；更新说明。
- v4.4.0-xikan：息屏与看屏整合为“息看”，蓝色 XK 托盘、桌面快捷方式，原 ScreenOff 归档移除。
- v4.3.3：DXGI GPU 抓屏 + GDI 回退；过滤 cloaked 设置窗口；手机“放大适应”横向滚动修复。
- v4.3.2：无人观看按需休眠、只编码当前目标、区域哈希复用帧、持久 GDI DIB 零拷贝。

## 开源许可证

本项目采用 **MIT** 许可证：允许使用、修改、分发和商用，只需保留版权声明与许可声明。详见 [LICENSE](LICENSE)。
