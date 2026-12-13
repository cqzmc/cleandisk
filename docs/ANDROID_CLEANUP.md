# Android 手机存储实施方案

## 范围和自审结论

Windows 通过系统 WPD 访问已解锁并切到 USB 文件传输的 Android 手机。连接页自动检测设备，展示设备报告的厂商、型号和内部存储容量、剩余空间。若已检测到 USB 设备但 Windows 尚未开放存储接口，页面显示「等待存储访问」并继续检测。「全部文件」包括 MTP 暴露的内部共享存储里可读取的根目录及用户文件夹。跳过 `Android/`、系统目录、隐藏对象、已知 App 目录和包名目录。自建目录、根目录文件以及受保护的文件在清单中仅供查看，清理仍限定在常见个人目录内。

「文件」可按目录、类型、名称和年月筛选，支持按时间或大小排序。时间优先使用设备报告的修改时间，缺失时采用创建时间。可选中常见个人目录中的媒体、文档、归档和镜像，下载或蓝牙接收目录中的安装包，以及 `Sounds/CallRecord` 中符合清理条件的录音。AI 分析复用现有抽屉，仅提供脱敏建议。

## 实施顺序

1. 优先通过 Windows WPD 批量读取文件属性，设备不支持时逐项读取。默认「扫描」仅建立文件目录索引、快捷分类（大视频、应用媒体、截屏、录屏、音频、安装包、陈旧大文件）与历史连接对比（脱敏持久化在 `android-history-v1.json`）；文件列表采用 20 项递增的「加载更多」分页模式，降低首屏资源开销。超过 64 KiB 的同体积文件在「重复文件」页按需比对（可按目录与体积阈值筛选，复用 `android-samples-v1.json` 样本指纹，重复组须有本次扫描的完整 BLAKE3 校验，并提供智能勾选策略）。「照片筛选」整合「相似照片」与「低质照片」（曝光不足/曝光过度/画面模糊），共享脱敏持久化视觉特征缓存 `android-image-cache-v1.json`，支持按目录筛选、推荐保留评分与并排原图对比。
2. 可见图片与视频行自动加载缩略图：优先读取匿名哈希命名的本地缩略图缓存 `android-thumb-cache-v1/`、WPD 嵌入式缩略图及 Windows Shell 缓存（`SIIGBF_INCACHEONLY`），大体积视频在后台按视口可见顺序逐个生成并缓存缩略图，无需打开预览即可在列表中直接展示。点击缩略图打开右侧抽屉时，图片直接加载高清原图流（HEIC/RAW 等经 WIC 1920px 高质量解码）并支持缩放查看，视频复用缓存帧或生成高清预览；音频可在抽屉内播放或选择系统应用。点击文件名或抽屉中的「资源管理器定位」通过 Windows Shell PIDL 直接打开设备内实际目录并选中该文件；点击灰色子路径保留应用内目录筛选。
3. 清理项默认不勾选，已确认的重复组至少保留一份。顶部提供「导出」（按原目录结构导出至本地并执行 BLAKE3 校验，可选仅导出副本或导出并清理）、「备份清理」与「直接删除」三个一级操作按钮，全过程通过通道实时展示文件进度与传输速率（MB/s）。后端在所有删除模式下校验清理资格、对象身份和已知保留副本。首个失败会中止后续处理。
4. 在恢复中心提供 Android 文件备份与资源管理器定位，由用户将副本通过 Windows 文件传输拷回所需目录。记录包含原相对路径、文件大小和内容校验值。保留原始像素文件内容，媒体库和云相册状态由相应 App 维护。

WPD 的普通对象 ID 只在当前会话内有效。重新打开设备后，以设备和存储标识、原目录与对象持久标识重新定位，再核对完整内容。 [微软 WPD 对象标识](https://learn.microsoft.com/en-us/windows/win32/api/portabledeviceapi/nf-portabledeviceapi-iportabledevicecontent-getobjectidsfrompersistentuniqueids) · [单对象删除接口](https://learn.microsoft.com/en-us/windows/win32/api/portabledeviceapi/nf-portabledeviceapi-iportabledevicecontent-delete)

## 验收

- 同体积不同内容、跨目录完全重复、保护目录、伴随文件、选择整组、源或保留项变化、备份失败、WPD 拒绝删除和中途断连。
- Windows 真机至少覆盖两家 Android 厂商，测试正常传输、锁屏、仅充电、拔线换机以及备份数与手机剩余空间的变化。真机写入只使用专门创建的测试文件。

后端用例运行 `cargo test -p cleandisk-gui --lib android::`。连接并解锁手机后，可运行 `cargo test -p cleandisk-gui --lib connected_phone_read_only -- --ignored --nocapture` 做真机只读验收。设置 `CLEANDISK_ANDROID_VERIFY_CONTENT=1` 可同时查重并抽查缩略图。设置 `CLEANDISK_ANDROID_VERIFY_SIMILAR=1` 可额外验收相似图片，结果只输出计数和状态。
