# GSH Studio 1.1.2 · build 24

Windows 使用[独立 MCP 客户端与原生采集程序](Docs/Windows.md)。下文为 macOS Studio 的手动共享与构建方式。

日常操作用 [DSH 插件](../DSH/visual-context/README.md)。直接指定应用名或窗口编号，插件按需启动后台采集。支持在单个窗口中连续翻页，也能通过 connect 更换窗口。启用插件的模型可以读取指定窗口并发送后台输入，图像会发给当前模型服务商。

Studio 用于手动共享。启动时不采集、不创建测试画布。选择窗口后可以看预览、开关应用音频或停止共享。本机同用户 CLI 可读取手动共享的窗口。独立 CLI 写入由面板上的客户端按钮开启，DSH 直接连接无需这一步。插件启动的采集通过 vision disconnect 停止。

## 构建与验证

在工程根目录执行 `./build.sh`，输出在 `build/release`。运行 `bash GSH/verify.sh "build/release/GSH Studio.app" --headless` 可检查签名，另行构建测试程序验证 Metal 与协议。省略 --headless 会创建测试窗口。需要单独的测试应用时运行 `bash GSH/build.sh build/tests --tests`。发行应用不提供练习和模拟传输入口。

[设计](DESIGN.md) · [CLI](Docs/Shell.md) · [后台输入实验](Experiments/Desktop/receiver/README.md)

开发构建完成后，从项目根目录运行 `node DSH/visual-context/discovery-live-test.mjs --listen --switch`，用两个独立的测试窗口验证自动附图、后台触发和换窗输入。
