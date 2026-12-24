import AppKit

struct Mark: Decodable {
    let kind: String, points: [CGFloat], color: Int, width: CGFloat, text: String?
}
struct Job: Decodable {
    let marks: [Mark], view: [CGFloat], crop: [CGFloat]
    let window: CGWindowID?
}
func drawMarks(_ job: Job, size: CGSize) {
    let w = size.width, h = size.height, v = job.view
    let unit = max(w / v[2], h / v[3]) / 1000
    for mark in job.marks {
        let p = mark.points, rgb = mark.color
        func at(_ i: Int) -> CGPoint {
            CGPoint(x:(p[i]-v[0])*w/v[2], y:(p[i+1]-v[1])*h/v[3])
        }
        let a = at(0)
        let color = NSColor(srgbRed: CGFloat(rgb >> 16)/255, green: CGFloat((rgb >> 8)&255)/255, blue: CGFloat(rgb&255)/255, alpha: 1)
        color.set()
        if let text = mark.text {
            let font = NSFont.systemFont(ofSize: max(1,mark.width*unit), weight:.semibold)
            let attrs:[NSAttributedString.Key:Any] = [.font:font,.foregroundColor:NSColor.white]
            let s = text.size(withAttributes:attrs), pad = font.pointSize * 0.32
            let box = CGRect(origin:a,size:CGSize(width:s.width+2*pad,height:s.height+pad))
            NSBezierPath(roundedRect:box,xRadius:pad,yRadius:pad).fill()
            text.draw(at: CGPoint(x:a.x+pad,y:a.y+pad/2),withAttributes:attrs)
            continue
        }
        let b = at(2)
        let box = CGRect(x:min(a.x,b.x),y:min(a.y,b.y),width:abs(b.x-a.x),height:abs(b.y-a.y))
        let path = NSBezierPath()
        path.lineWidth = max(1,mark.width*unit)
        path.lineCapStyle = .round
        path.lineJoinStyle = .round
        switch mark.kind {
        case "rect": path.appendRect(box)
        case "oval": path.appendOval(in:box)
        default:
            path.move(to:a)
            for i in stride(from:2,to:p.count,by:2) { path.line(to:at(i)) }
            if mark.kind == "arrow" {
                let angle = atan2(a.y-b.y,a.x-b.x)
                let length = min(hypot(a.y-b.y,a.x-b.x)*0.45, path.lineWidth*5)
                for d in [-0.55,0.55] {
                    path.move(to:b)
                    path.line(to:CGPoint(x:b.x+cos(angle+d)*length,y:b.y+sin(angle+d)*length))
                }
            }
        }
        path.stroke()
    }
}
final class Overlay: NSView {
    let job: Job
    init(_ job: Job) { self.job = job; super.init(frame:.zero) }
    required init?(coder:NSCoder) { nil }
    override var isFlipped: Bool { true }
    override func draw(_ dirtyRect:NSRect) { drawMarks(job, size:bounds.size) }
}

let job = try JSONDecoder().decode(Job.self, from:Data(contentsOf:URL(fileURLWithPath:CommandLine.arguments[1])))
if let id = job.window {
    let app = NSApplication.shared
    app.setActivationPolicy(.prohibited)
    app.finishLaunching()
    let panel = NSPanel(contentRect:.zero, styleMask:[.borderless,.nonactivatingPanel], backing:.buffered, defer:false)
    panel.isOpaque = false
    panel.backgroundColor = .clear
    panel.ignoresMouseEvents = true
    panel.hasShadow = false
    panel.hidesOnDeactivate = false
    panel.contentView = Overlay(job)
    func follow() {
        guard let rows = CGWindowListCopyWindowInfo(.optionAll,0) as? [[String:Any]] else { exit(10) }
        guard let row = rows.first(where: { $0[kCGWindowNumber as String] as? UInt32 == id }) else { exit(11) }
        guard let dict = row[kCGWindowBounds as String] as? NSDictionary,
              var frame = CGRect(dictionaryRepresentation:dict),
              let screen = NSScreen.screens.first else { exit(12) }
        guard row[kCGWindowIsOnscreen as String] as? Bool == true else { panel.orderOut(nil); return }
        frame.origin.y = screen.frame.maxY - frame.maxY
        if panel.frame != frame { panel.setFrame(frame,display:true) }
        if !panel.isVisible { panel.order(.above,relativeTo:Int(id)) }
    }
    follow()
    FileHandle.standardOutput.write(Data("ready\n".utf8))
    DispatchQueue.global().async { _ = FileHandle.standardInput.readDataToEndOfFile(); DispatchQueue.main.async { exit(0) } }
    Timer.scheduledTimer(withTimeInterval:0.15,repeats:true) { _ in follow() }
    app.run()
} else {
    guard let src = NSBitmapImageRep(data: FileHandle.standardInput.readDataToEndOfFile()), let image = src.cgImage else { exit(2) }
    let size = CGSize(width:image.width,height:image.height)
    let c = job.crop
    let bounds = CGRect(origin:.zero,size:size)
    let box = CGRect(x:c[0]*size.width,y:c[1]*size.height,width:(c[2]-c[0])*size.width,height:(c[3]-c[1])*size.height).integral.intersection(bounds)
    guard !box.isEmpty, let ctx = CGContext(data:nil,width:Int(box.width),height:Int(box.height),bitsPerComponent:8,bytesPerRow:0,space:CGColorSpace(name:CGColorSpace.sRGB)!,bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue) else { exit(3) }
    ctx.translateBy(x:-box.minX,y:box.maxY-size.height)
    ctx.draw(image,in:bounds)
    ctx.translateBy(x:0,y:size.height)
    ctx.scaleBy(x:1,y:-1)
    NSGraphicsContext.current = NSGraphicsContext(cgContext:ctx,flipped:true)
    drawMarks(job,size:size)
    guard let output = ctx.makeImage(), let png = NSBitmapImageRep(cgImage:output).representation(using:.png,properties:[:]) else { exit(4) }
    FileHandle.standardOutput.write(png)
}
