# 推理期间的预设与 PTC 验证

2026-12-17 · macOS · GSH 1.1.2 · 插件 0.7.13 · DSH 0.3.0-rc.3

原生测试启动一个独立、置底、鼠标穿透的测试窗。生成器在返回 finish 前改变区域外文字，再改变按钮文字。GPU 比较完成时通过区域掩码唤醒订阅，插件重新查询 AX、匹配按钮并按压。测试窗内的独立状态变为 DONE 后生成器才可以结束。一次观测为 51 ms，含测试驱动和 15 ms 间隔的状态检查，不代表分位延迟。逐通道差异阈值设为 1 时曾有额外唤醒，默认值调整为 8。漏检细小变化时可显式下调 minDelta。完全静止时只有超时续等，没有截图循环。

DSH 本地模拟适配器用于延迟结束模型请求。无头 Chrome 的 DOM 监听在生成期间处理了测试按钮，流结束后不再触发。此处未调用收费服务。浏览器 DOM 变化和原生 GPU 变化各自独立。启用监听期间页面状态可能领先于当前模型看到的图，下一轮再判断动作效果。

PTC 独立测试载入桌面版 DSH 自带的 ToolsService、PtcToolRegistry、NodePtcRuntime 和只读沙箱。入口调用真实 run_code，测试会话、宿主策略配置和 TypeScript 输入由夹具提供。跨调用复用变量和预设，控件查询后循环点击三次，独立核实 Chrome 标题记录的计数。程序再次调用 frame 并读取 1024×640 图像。未测试实际聊天预设是否已启用 PTC，也未度量云端模型推理。

在正常登录的 macOS 会话运行。真实桌面测试只操作自建夹具，需要屏幕录制和辅助功能权限。下列命令从项目根开始，PTC 测试使用 /opt/homebrew/bin/node。

```sh
./check.sh
cd DSH/visual-context
node discovery-live-test.mjs --listen
host="/Applications/DeepSeek Harness.app/Contents/MacOS/DeepSeek Harness"
ELECTRON_RUN_AS_NODE=1 "$host" offline.cjs "$(mktemp -d)" ./index.mjs --chrome --program
ELECTRON_RUN_AS_NODE=1 "$host" ptc-test.cjs . --chrome
```
