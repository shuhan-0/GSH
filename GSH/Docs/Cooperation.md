# 多个规划者如何共用输入

一个任务创建一个调度器。单模型默认路径不创建它。宿主决定是否调用模型、调用几个和何时停止。GSH 接收结构化提交，不监听聊天正文和推理文本。

## 接力

行为树由宿主持有。观察条件和分支选择留在宿主，GSH 只保存当前选中分支的待执行动作组。多个规划者可以读取同一份快照。A 已经开始拖动时，B 可以补上后续点击，C 也能依据新画面改掉这个点击。修改要提交读到的版本。另一人先提交或执行器已取走下一组时，旧版本会失效。已开始的一组不会被替换或重放。动作组内的多条 hand 指令保持顺序，组间可以让出输入。

## 并行

一个行为固定一个会话、进程和窗口。不同分支可分别等待、修订和停止。按窗口、应用进程和 Studio 连接协调输入。同进程窗口可能共享按键目标，同一个 Studio 一次只执行一个写操作，因此它们按组排队。独立进程且独立连接可以并发派发。同窗划分观察区不代表有两套键盘焦点。

## 边界

只支持已有后台授权。进程或窗口变化、连接断开、请求失败时结束当前行为，不自动重试或切到前台。取消停止后续组，正在派发的事件可能已生效。成功回执只证明派发，画面由宿主观察。任务结束必须释放所有行为。多个独立宿主间不共享队列。

## 宿主接入

Studio 1.1.2 build 20 提供 background-window.v1。0.7.15 插件包内的 cooperation.mjs 由宿主显式导入，普通 DSH 工具表保持原样。使用 build/release 的应用和插件，旧应用缺少协议时会返回 background_window_unsupported。宿主把已配对的 Unix socket 路径、session、client 以及目标 pid 和 window 组成 binding。使用整屏共享时，pid 和 window 来自该显示器的 windows。不要把连接凭据提供给规划者。

下例从项目根目录导入，交给调用方的两个规划函数接收快照，返回 hand 字符串数组。规划者身份由宿主填写。

```js
import {createBus, backgroundWindow} from './DSH/visual-context/cooperation.mjs'

async function work(bindingA, bindingB, planA, planB, signal) {
  const bus = createBus()
  try {
    const [a,b] = await Promise.all([bindingA,bindingB].map(async binding =>
      bus.behavior(await backgroundWindow(binding, signal), signal)))
    async function start(behavior, author, plan) {
      const view = behavior.snapshot()
      const groups = await plan(view)
      behavior.submit({base:view.version, author, groups})
      return behavior.run()
    }
    return await Promise.allSettled([start(a,'A',planA), start(b,'B',planB)])
  } finally {
    bus.close()
  }
}
```

接力时多个规划函数共用 a。先获取快照，再异步规划，提交时沿用原版本。遇到 stale_plan 时重新观察，不能直接给旧动作换新版本号。下面一段在 a.run() 运行期间调用，空闲时提交后还要调用 run()。运行中重复调用会报 already_running。

```js
const view = a.snapshot()
const groups = await correct(view)
a.submit({base:view.version, author:'C', groups, mode:'replace'})
if (!a.snapshot().running) await a.run()
```

- groups 例如 `['click 310 260\ntype hello', 'wait 150', 'key enter']`。同一字符串内的动作不与其他协作组交错。单独的 wait 让出输入资源。坐标按整个目标窗口 0–1000 计算，不受 DSH 当前裁剪影响。zoom 和 full 留在观察端。
- replace 替换所有还没有开始的组，append 追加，空数组替换即清空待执行部分。快照版本只针对计划，不保证画面新鲜。按需由宿主重新观察。
- run 的 done 统计完成的组，失败的 partial 是组内 hand 回执。失败后行为关闭。取消用 cancel()，已发出的组会等待回执或超时。若某组超时，原生动作可能仍在进行。不要自动补发。
- 仅同一 bus 中的行为参加资源调度。常规 hand、临时监听器和其他进程不会自动加入。连接由宿主管理，任务结束或切换目标时关闭 bus 并等待运行中的调用结束。

## 验证范围

`./check.sh` 包含接力、排队时更正、同进程及同连接互斥、独立目标并发、取消和部分失败。使用真实 hand 编译和模拟 IPC。`GSH/verify.sh` 的无窗口检查另测原生 PID 与窗口绑定。没有让多个真实模型同时操作第三方应用，也没有证明用户打字时应用焦点互不影响。
