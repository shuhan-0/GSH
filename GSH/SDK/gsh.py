"""GSH Studio: local Unix-domain client. No non-standard packages."""
import argparse
import base64
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time
import uuid


class ShellError(RuntimeError):
    pass


def default_socket():
    if "GSH_SOCKET" in os.environ:
        return os.environ["GSH_SOCKET"]
    root = subprocess.check_output(["/usr/bin/getconf", "DARWIN_USER_TEMP_DIR"], text=True).strip()
    return str(Path(root) / "gsh-studio/shell.sock")


class Shell:
    def __init__(self, path=None):
        self.path = path or default_socket()
        self.client = os.environ.get("GSH_CLIENT") or str(uuid.uuid4())
        self.session = None
        status = self.call("status")
        self.session = status["session"]
        self.api = status.get("api")
        self.features = status.get("features",[])

    def call(self, op, **args):
        if op in ("subscribe","next","unsubscribe","image") and "vision.v1" not in self.features:
            raise ShellError("需要 GSH Studio 0.8 或更新版本")
        req = dict(args, op=op, session=self.session)
        if op in ("request","run","press","set","type","key","move","click","scroll","scroll-to","hand-status","release"):
            if (op in ("scroll-to","hand-status","release") or any(k in args for k in
                ("imageID","display","button","count","dx","scope"))) and "hand.v1" not in self.features:
                raise ShellError("需要 GSH Studio 0.9 以核验操作参数")
            if self.api != "0.7":
                raise ShellError("请用 GSH Studio 0.7 开启 CLI，旧服务不能核验新写入参数")
            req["client"] = self.client
        raw = (json.dumps(req, ensure_ascii=False, allow_nan=False) + "\n").encode()
        if len(raw) > 65536:
            raise ShellError("请求超过 64 KiB")
        with socket.socket(socket.AF_UNIX) as sock:
            sock.settimeout(90 if op in ("ocr","see") else 20)
            sock.connect(self.path)
            sock.sendall(raw)
            with sock.makefile("rb") as stream:
                data = stream.readline(48 * 1024 * 1024)
                if op == "image" and data:
                    meta=json.loads(data)
                    if meta.get("ok") and meta["result"].get("encoding")=="png":
                        result=meta["result"]
                        length=result["bytes"]
                        if not 1 <= length <= 32_000_000 or result["session"]!=self.session:
                            raise ShellError("图像头无效")
                        result["data"]=stream.read(length)
                        if len(result["data"])!=length or not result["data"].startswith(b"\x89PNG\r\n\x1a\n"):
                            raise ShellError("图像传输不完整")
                        return result
        if not data:
            raise ShellError("连接中断，操作结果未知，请核对后再继续")
        resp = json.loads(data)
        if not resp.get("ok"):
            raise ShellError(resp.get("error", "无效响应"))
        result = resp["result"]
        if op == "status" and self.session and result["session"] != self.session:
            raise ShellError("来源已切换，请重新绑定")
        return result

    def run(self, steps, timeout=30, background=False):
        job = self.call("run", steps=steps, timeout=timeout)["id"]
        if background:
            return job
        end = time.monotonic() + min(300, timeout) + 5
        try:
            while time.monotonic() < end:
                items = self.call("jobs")["jobs"]
                item = next((j for j in items if j["id"] == job), None)
                if not item:
                    raise ShellError("作业已过期")
                if item["state"] != "running":
                    if item["state"] != "done":
                        raise ShellError(item["state"] + " " + item["message"])
                    return item
                time.sleep(.05)
        except KeyboardInterrupt:
            self.call("cancel", id=job)
            raise
        raise ShellError("等待回执超时，请查询 jobs")

    def wait(self, timeout=10, **condition):
        return self.run([dict(condition, op="wait", timeout=timeout)], timeout=timeout+1)

    def watch(self, seconds=10, kind=None):
        cursor = self.call("status")["seq"]
        end = time.monotonic()+seconds
        while time.monotonic() < end:
            response = self.call("events", since=cursor)
            if response["gap"]:
                yield {"kind": "gap", "after": cursor}
            for event in response["events"]:
                if kind is None or event["kind"] == kind:
                    yield event
            cursor = response["seq"]
            time.sleep(.1)

    def audio(self, since=0):
        packet=self.call("audio", since=since)
        packet["pcm"]=base64.b64decode(packet["pcm"],validate=True)
        return packet

    def image(self, **options):
        return self.call("image",delivery="binary",**options)

    def subscribe(self, **options):
        return self.call("subscribe",**options)

    def next(self, subscription, since=0):
        return self.call("next", subscription=subscription,since=since)

    def unsubscribe(self, subscription):
        return self.call("unsubscribe", subscription=subscription)

    def snapshot(self, rect=None):
        result = self.call("snapshot", **({"rect": rect} if rect else {}))
        return base64.b64decode(result["png"], validate=True)


def main():
    parser = argparse.ArgumentParser(description="操作 Studio 当前绑定的单个窗口。切换来源后需重新启用。")
    sub = parser.add_subparsers(dest="op", required=True)
    p=sub.add_parser("image",help="读取当前或指定版本的 PNG")
    p.add_argument("output", type=Path)
    p.add_argument("--subscription")
    p.add_argument("--version")
    p.add_argument("--rect",type=float,nargs=4,metavar=("X","Y","W","H"))
    p.add_argument("--max-edge",dest="maxEdge",type=int,default=0)
    p=sub.add_parser("subscribe",help="订阅像素变化，first 保留首次变化图像，events 持续记录事件")
    p.add_argument("--policy",choices=("first","events"),default="first")
    p.add_argument("--ttl",type=int,default=30,help="从订阅开始计时，1 到 300 秒")
    p.add_argument("--min-delta",dest="minDelta",type=int,default=1,help="触发所需的最小单通道差，1 到 255，默认 1")
    p.add_argument("--hz",type=float,default=0,help="events 通知频率上限，0 不合并")
    p.add_argument("--rect",type=float,nargs=4,metavar=("X","Y","W","H"))
    p=sub.add_parser("next",help="读取变化游标和保留状态")
    p.add_argument("subscription")
    p.add_argument("--since",type=int,default=0)
    sub.add_parser("unsubscribe",help="只释放指定订阅").add_argument("subscription")
    for op in ("image","subscribe","next","unsubscribe"):
        sub.choices[op].add_argument("--session",help="必须与首次查询的会话一致")
    for cmd in ("status","jobs","cancel","ax"):
        sub.add_parser(cmd)
    sub.add_parser("request",help="发起当前客户端的窗口写入授权请求")
    sub.add_parser("receipt").add_argument("action_id")
    p = sub.add_parser("see",help="列出可见控件，缺少 AX 时尝试 OCR")
    p.add_argument("--name")
    p.add_argument("--role")
    p.add_argument("--identifier")
    p.add_argument("--fast",action="store_true")
    for cmd in ("ocr","snapshot","focus","wait"):
        p = sub.add_parser(cmd)
        p.add_argument("--rect", nargs=4, type=float, metavar=("X","Y","W","H"), required=cmd=="focus")
        if cmd=="ocr":
            p.add_argument("--fresh",action="store_true")
            p.add_argument("--fast",action="store_true",help="低延迟英文模式")
        if cmd=="snapshot":
            p.add_argument("output", type=Path)
        if cmd=="wait":
            cond = p.add_mutually_exclusive_group(required=True)
            cond.add_argument("--state")
            cond.add_argument("--stable", type=int, help="稳定毫秒数")
            cond.add_argument("--changed", action="store_true")
            cond.add_argument("--text")
            cond.add_argument("--element")
            cond.add_argument("--loud",type=float,help="应用电平下限 dBFS")
            p.add_argument("--timeout", type=float, default=10)
    sub.add_parser("audio").add_argument("--since",type=int,default=0)
    p = sub.add_parser("watch")
    p.add_argument("--seconds", type=float, default=10)
    p.add_argument("--kind")
    p = sub.add_parser("run")
    p.add_argument("file", type=Path)
    p.add_argument("--background", action="store_true")
    p.add_argument("--timeout", type=float, default=30)
    for cmd in ("move","click","scroll"):
        p = sub.add_parser(cmd)
        p.add_argument("x", type=float)
        p.add_argument("y", type=float)
        if cmd=="scroll":
            p.add_argument("delta", type=int)
    for cmd in ("press","set"):
        p=sub.add_parser(cmd)
        p.add_argument("name",help="精确名称或 see 返回的 @引用")
        if cmd == "set":
            p.add_argument("text")
        p.add_argument("--role")
        p.add_argument("--id",dest="action_id")
        p.add_argument("--expect",help="等待新出现的精确控件名称")
        p.add_argument("--timeout",type=float,default=3)
    sub.add_parser("key").add_argument("key")
    sub.add_parser("type").add_argument("text")
    args = {k:v for k,v in vars(parser.parse_args()).items() if v is not None}
    op = args.pop("op")
    if op in ("press","set") and args["name"].startswith("@"):
        args["ref"]=args.pop("name")
    if op=="request" and not os.environ.get("GSH_CLIENT"):
        raise ShellError('请先在同一终端执行 export GSH_CLIENT="$(uuidgen)"')
    app = Shell()
    if args.pop("session", app.session) != app.session:
        raise ShellError("session_changed")
    if op=="watch":
        for item in app.watch(**args):
            print(json.dumps(item,ensure_ascii=False),flush=True)
        return
    if op=="run":
        steps=json.loads(args.pop("file").read_text(encoding="utf8"))
        result=app.run(steps,**args)
    elif op=="wait":
        result=app.wait(**args)
    elif op=="image":
        path=args.pop("output")
        result=app.image(**args)
        data=result.pop("data")
        with path.open("xb") as f:
            f.write(data)
        result["path"]=str(path)
    elif op=="snapshot":
        path=args.pop("output")
        data=app.snapshot(**args)
        with path.open("xb") as f:
            f.write(data)
        result={"path":str(path),"bytes":len(data)}
    else:
        result=app.call(op,**args)
    print(json.dumps(result,ensure_ascii=False,indent=None if op=="see" else 2))
    if result.get("result") == "unknown":
        sys.exit(2)


if __name__=="__main__":
    try:
        main()
    except FileNotFoundError as exc:
        sys.exit(f"路径不存在，请检查参数并在 Studio 作业页开启 CLI。{exc}")
    except (ShellError,OSError,ValueError) as exc:
        sys.exit(str(exc))
