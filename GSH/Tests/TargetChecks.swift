import AppKit

func targetChecks() throws {
  let a = Node(
    ["name": "Share", "role": "button", "enabled": true],
    frame: CGRect(x: 1, y: 1, width: 12, height: 12))
  let moved = Node(a.item, frame: CGRect(x: 1, y: 2, width: 12, height: 12))
  let label = Node(["name": "Share", "role": "text", "enabled": false])
  let named: Object = ["name": "Share"]
  let scan = Scan(nodes: [a, label])
  _ = try scan.resolve(["name": "Share", "role": "button"], nil)
  _ = try scan.resolve([:], a)
  for reason in ["node_limit","deadline","ax_read"] {
    let partial = Scan(nodes:[a],reason:reason)
    _ = try partial.resolve(named,nil)
    _ = try partial.resolve([:],a)
  }
  for (query, input, old) in [
    (scan, named, nil as Node?),
    (Scan(nodes: [a], reason: "node_limit"), ["name":"Absent"], nil),
    (Scan(nodes: [a], reason: "deadline"), ["name":"Absent"], nil),
    (Scan(nodes: [a], reason: "ax_read"), ["name":"Absent"], nil),
    (Scan(nodes: [moved]), named, a),
    (Scan(nodes: [label]), named, nil),
  ] {
    var rejected = false
    do { _ = try query.resolve(input, old) } catch { rejected = true }
    try ensure(rejected, "unexpected target accepted")
  }
  print("PASS 6 synthetic target refusals + partial AX lookup, role and ref selection")
}

func handChecks() throws {
  try desktopChecks()
  try ensure(HandScope.automatic.directScope == .background, "legacy actions must stay directed")
  try ensure(HandScope.automatic.permitsInput("system") && HandScope.automatic.permitsInput("window"), "automatic routes")
  try ensure(HandScope.background.permitsInput("window") && !HandScope.background.permitsInput("system"), "background scope")
  for via in [nil, "wheel", "line", "ax"] as [String?] {
    try ensure(HandScope.foreground.scrollRoute(via) == (via == "ax" ? "ax" : "system"), "foreground routing")
    for scope in [HandScope.legacy, .background] {
      try ensure(scope.scrollRoute(via) == (via == "ax" ? "ax" : "pid"), "pid routing")
    }
  }
  print("PASS foreground / background / legacy wheel routes (no dispatch)")
  let group = CGRect(x:0,y:0,width:200,height:100)
  let link = CGRect(x:30,y:20,width:40,height:30)
  let center = CGPoint(x:40,y:35)
  try ensure(betterHit(link,center,group.width*group.height) &&
             !betterHit(group,center,link.width*link.height) &&
             !betterHit(link,.zero,.infinity), "AX nested point")
  func rejects(_ body: () throws -> Void) throws {
    do { try body() } catch { return }
    throw Problem("unsafe operation accepted")
  }
  let bound: Object = ["window": UInt32(8), "backgroundPID": Int32(41)]
  try HandScope.background.checkBackgroundTarget(bound, Destination(41,8))
  try rejects { try HandScope.background.checkBackgroundTarget(bound, Destination(42,8)) }
  try rejects { try HandScope.background.checkBackgroundTarget(bound, Destination(41,9)) }
  try rejects { try HandScope.foreground.checkBackgroundTarget(bound, Destination(41,8)) }
  try HandScope.foreground.checkBackgroundTarget([:], nil)
  print("PASS explicit background window and process binding (no dispatch)")
  for name in HandScope.controls + HandScope.direct {
    for front: Bool? in [true, false, nil] {
      try HandScope.background.check(name, front: front)
    }
    if HandScope.direct.contains(name) {
      try rejects { try HandScope.foreground.check(name, front: false) }
    }
    try HandScope.foreground.check(name, front: true)
  }
  try rejects { try HandScope.background.check("unsupported", front: false) }
  let text = String(repeating: "测", count: 19) + "🧪" + String(repeating:"abc",count:100)
  let chunks = unicodeParts(text)
  try ensure(chunks.allSatisfy { $0.count <= 20 } && chunks.map { String(decoding:$0,as:UTF16.self) }.joined() == text,"unicode chunks")
  let mark = FrameMark(
    session: "A", epoch: 1, number: 2, frame: 6, revision: 8, arrival: nil, geometry: 4, skipped: 0,
    width: 1600, height: 1200)
  let m = ImagePointMap(
    mark: mark, crop: Box(x: 400, y: 300, w: 800, h: 600), width: 400, height: 300)
  let c: [Double] = [0, 0, 800, 600, 1, 2]
  let next = FrameMark(session:"A",epoch:1,number:3,frame:7,revision:9,arrival:nil,geometry:4,skipped:0,width:1600,height:1200)
  _ = try m.point(x:0,y:0,display:nil,current:next,geometry:4,content:c)
  try ensure(try m.validate(next, geometry:4), "stale flag")
  try rejects { _ = try m.validate(next, geometry:4, strict:true) }
  let padded = try m.point(x:0,y:0,display:nil,current:next,geometry:4,content:[0,50,800,500,1,2])
  try ensure(abs(padded.1 - 0.201) < 0.0001, "letterbox")
  try rejects { _ = try m.point(x:0,y:0,display:nil,current:next,geometry:5,content:c) }
  let a = try m.point(x: 0, y: 0, display: nil, current: mark, geometry: 4, content: c)
  try ensure(abs(a.0 * 1600 - 401) < 0.001 && abs(a.1 * 1200 - 301) < 0.001, "coordinate roundtrip")
  let b = try m.point(x: 199, y: 149, display: [200, 150], current: mark, geometry: 4, content: c)
  try ensure(abs(b.0 * 1600 - 1198) < 0.001 && abs(b.1 * 1200 - 898) < 0.001, "resampled point")
  for (x, y, g) in [(0, 0, 5), (400, 1, 4), (-1, 0, 4), (10, 300, 4)] {
    try rejects {
      _ = try m.point(
        x: Double(x), y: Double(y), display: nil, current: mark, geometry: g, content: c)
    }
  }
  try rejects { _ = try m.point(x: 10, y: 10, display: nil, current: nil, geometry: 4, content: c) }
  try rejects {
    _ = try m.point(
      x: 10, y: 10, display: nil, current: mark, geometry: 4, content: [1, 0, 800, 600, 1, 2])
  }
  try rejects {
    _ = try m.point(x: 10, y: 10, display: [200, 200], current: mark, geometry: 4, content: c)
  }
  let stroke = try Stroke.parse("cmd+shift+z")
  try ensure(stroke.code == 6 && stroke.flags == [.maskCommand, .maskShift], "shortcut")
  try rejects { _ = try Stroke.parse("cmd+cmd+w") }
  try rejects { _ = try Stroke.parse("unsupported") }
  print("PASS hand scope, unicode, strict and advisory freshness, crop, rescale, stale geometry, shortcuts (no dispatch)")
}

func desktopChecks() throws {
  func row(_ id: Int, _ frame: CGRect, layer: Int = 0) -> Object {
    [kCGWindowIsOnscreen as String: true, kCGWindowOwnerPID as String: NSNumber(value:id+10),
     kCGWindowNumber as String: NSNumber(value:id),
     kCGWindowLayer as String: NSNumber(value:layer),
     kCGWindowBounds as String: frame.dictionaryRepresentation]
  }
  let frame = CGRect(x:-1000,y:100,width:1000,height:800)
  var hidden = row(5,frame)
  hidden.removeValue(forKey: kCGWindowIsOnscreen as String)
  try ensure(DesktopWindow(hidden)?.onScreen == false, "off-Space catalog")
  let d = Desktop(frame,rows:[hidden,row(1,frame,layer:20),
    row(2,CGRect(x:-600,y:200,width:400,height:400)),
    row(3,frame),row(4,CGRect(x:10,y:10,width:40,height:40))])
  try ensure(d.windows.map{$0.target.id} == [2,3], "desktop filter")
  let a = try d.route(nil,x:0.5,y:0.375)
  try ensure(a.0.target.id == 2 && a.1 == CGPoint(x:0.25,y:0.5), "frontmost hit")
  let b = try d.route(Destination(13,3),x:0.5,y:0.375)
  try ensure(b.0.target.id == 3 && b.1 == CGPoint(x:0.5,y:0.375), "occluded target")
  try ensure((try? d.resolve(4)) == nil, "outside display")
  try ensure((try? d.route(Destination(12,2),x:0.1,y:0.1)) == nil, "wrong window")
  try ensure((try? d.route(Destination(19,3),x:0.5,y:0.5)) == nil, "reused id")
  print("PASS desktop routing, negative origin, overlap, explicit target, wrong process, display bounds")
}
