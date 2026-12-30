# MijiaIPP

非官方跨平台米家口袋打印机 Pro（`xiaomi.printer.ricott`）IPP Everywhere / AirPrint 桌面打印服务，支持 macOS、Windows 与 Linux。

通过经典蓝牙连接系统已配对的打印机，并在局域网内暴露标准 IPP 打印队列与 mDNS / DNS-SD 广播，使 iOS、Android 以及桌面系统无需安装专用驱动即可直接打印。

## 功能特性

- **免驱局域网打印**：实现 IPP 2.0 / IPP Everywhere / AirPrint 协议（默认监听 `0.0.0.0:8631`）与 `_ipp._tcp` / `_printer._tcp` DNS-SD 自动发现，设备离线时自动撤回广播。
- **多文档格式与满幅渲染**：支持 `PDF`、`JPEG`、`PWG Raster`、`URF`；支持 `print-scaling`（含 `fill` 满幅裁切）及横图自动旋转，按原生 `1040 × 1560` 分辨率输出到 2×3 英寸相纸。
- **蓝牙状态与实时信息**：自动读取系统已配对的 `米家口袋打印机Pro`，通过 SPP 定时轮询在线状态、电池电量、固件版本与序列号，并在执行打印任务前实时复查机身状态。
- **单进程托盘桌面端**：提供设备详情、IPP 地址复制、打印队列阶段与实时进度展示。

## 使用方法

1. 系统蓝牙设置中完成 `米家口袋打印机Pro-XXXX` 配对。
2. 启动 **MijiaIPP**，应用会自动连接并验证已配对的打印机（休眠或关机时显示为离线，唤醒后自动上线或点击「刷新设备」立即重连）。
3. 在同一局域网下的手机或电脑系统中直接选择该打印机发起打印。

## License

[GPL-3.0-or-later](https://www.gnu.org/licenses/gpl-3.0.html)

## Credit

协议参考：[tuat-yate/xiaomi-photo-printer](https://github.com/tuat-yate/xiaomi-photo-printer)
