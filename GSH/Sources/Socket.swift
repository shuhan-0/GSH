import Darwin
import Foundation

// User-private directory and same-UID peer. One request and one response per connection.
final class RPC {
  let path: String
  private let queue = DispatchQueue(label: "gsh.accept")
  private let slots = DispatchSemaphore(value: 8)
  private var source: DispatchSourceRead?
  private let handler: (Object, @escaping (Object) -> Void) -> Void
  init(_ handler: @escaping (Object, @escaping (Object) -> Void) -> Void) throws {
    self.handler = handler
    var root = [CChar](repeating: 0, count: 1024)
    guard confstr(_CS_DARWIN_USER_TEMP_DIR, &root, root.count) > 0 else {
      throw Problem("缺少用户临时目录")
    }
    let dir = String(cString: root) + "gsh-studio"
    if mkdir(dir, 0o700) != 0 && errno != EEXIST { throw Problem("无法创建私有目录") }
    var st = stat()
    try ensure(
      lstat(dir, &st) == 0 && st.st_uid == getuid() && (st.st_mode & 0o170777) == 0o040700, "非私有目录")
    let suffix = CommandLine.arguments.contains("--isolated") ? "-\(getpid())" : ""
    path = dir + "/shell" + suffix + ".sock"
    let fd = socket(AF_UNIX, SOCK_STREAM, 0)
    try ensure(fd >= 0, "无法创建 Unix socket")
    var address = sockaddr_un()
    address.sun_family = sa_family_t(AF_UNIX)
    let data = path.utf8CString
    if data.count > MemoryLayout.size(ofValue: address.sun_path) {
      close(fd)
      throw Problem("Socket 路径过长")
    }
    withUnsafeMutableBytes(of: &address.sun_path) { dest in
      data.withUnsafeBytes { dest.copyBytes(from: $0) }
    }
    let length = socklen_t(MemoryLayout<sockaddr_un>.size)
    address.sun_len = UInt8(length)
    func use(_ f: (UnsafePointer<sockaddr>, socklen_t) -> Int32) -> Int32 {
      withUnsafePointer(to: &address) { p in
        p.withMemoryRebound(to: sockaddr.self, capacity: 1) { f($0, length) }
      }
    }
    if lstat(path, &st) == 0 {
      let check = socket(AF_UNIX, SOCK_STREAM, 0)
      let exists = use { Darwin.connect(check, $0, $1) }
      let stale = exists < 0 && errno == ECONNREFUSED
      close(check)
      if stale && (st.st_mode & 0o170000) == 0o140000 && st.st_uid == getuid() { unlink(path) }
    }
    guard use({ Darwin.bind(fd, $0, $1) }) == 0, chmod(path, 0o600) == 0, listen(fd, 8) == 0 else {
      close(fd)
      throw Problem("接口已被占用或无法绑定")
    }
    _ = fcntl(fd, F_SETFL, O_NONBLOCK)
    let source = DispatchSource.makeReadSource(fileDescriptor: fd, queue: queue)
    source.setEventHandler { [weak self] in self?.acceptOne(fd) }
    source.setCancelHandler { close(fd) }
    self.source = source
    source.resume()
  }
  func shutdown() {
    if let source {
      source.cancel()
      unlink(path)
      self.source = nil
    }
  }
  deinit { shutdown() }
  private func acceptOne(_ fd: Int32) {
    let c = accept(fd, nil, nil)
    guard c >= 0 else { return }
    var uid = uid_t()
    var gid = gid_t()
    guard getpeereid(c, &uid, &gid) == 0, uid == getuid(), slots.wait(timeout: .now()) == .success
    else {
      close(c)
      return
    }
    let gate = slots
    _ = fcntl(c, F_SETFL, 0)
    _ = fcntl(c, F_SETNOSIGPIPE, 1)
    var timeout = timeval(tv_sec: 4, tv_usec: 0)
    for opt in [SO_RCVTIMEO, SO_SNDTIMEO] {
      _ = setsockopt(c, SOL_SOCKET, opt, &timeout, socklen_t(MemoryLayout<timeval>.size))
    }
    DispatchQueue.global().async { [weak self] in
      var data = Data()
      var buf = [UInt8](repeating: 0, count: 4096)
      while data.count < 65536 {
        let n = Darwin.read(c, &buf, 4096)
        if n <= 0 { break }
        data.append(contentsOf: buf.prefix(n))
        if data.last == 10 { break }
      }
      guard data.count <= 65536, data.last == 10,
        let query = try? JSONSerialization.jsonObject(with: data) as? Object
      else {
        close(c)
        gate.signal()
        return
      }
      DispatchQueue.main.async { [weak self] in
        guard let self, self.source != nil else {
          close(c)
          gate.signal()
          return
        }
        self.handler(query) { result in
          DispatchQueue.global().async {
            defer {
              close(c)
              gate.signal()
            }
            var header = result
            var blob: Data?
            if var body = header["result"] as? Object,
              let data = body.removeValue(forKey: "_binary") as? Data
            {
              blob = data
              body["encoding"] = "png"
              header["result"] = body
            }
            guard var d = try? JSONSerialization.data(withJSONObject: header) else { return }
            d.append(10)
            if let blob { d.append(blob) }
            d.withUnsafeBytes { ptr in
              var offset = 0
              while offset < ptr.count {
                let n = Darwin.write(c, ptr.baseAddress! + offset, ptr.count - offset)
                if n <= 0 { break }
                offset += n
              }
            }
          }
        }
      }
    }
  }
}
