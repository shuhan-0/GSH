import MetalKit
import SwiftUI

struct MetalPreview: NSViewRepresentable {
  let model: Inspector
  final class Renderer: NSObject, MTKViewDelegate {
    let model: Inspector
    init(_ m: Inspector) { model = m }
    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}
    func draw(in view: MTKView) {
      guard let pass = view.currentRenderPassDescriptor, let target = view.currentDrawable,
        let cmd = model.gpu.queue.makeCommandBuffer(),
        let e = cmd.makeRenderCommandEncoder(descriptor: pass)
      else { return }
      if let s = model.canvas, !s.first {
        e.setRenderPipelineState(model.gpu.render)
        e.setFragmentTexture(s.output, index: 0)
        e.drawPrimitives(type: .triangle, vertexStart: 0, vertexCount: 3)
      }
      e.endEncoding()
      cmd.present(target)
      cmd.commit()
    }
  }
  func makeCoordinator() -> Renderer { Renderer(model) }
  func makeNSView(context: Context) -> MTKView {
    let v = MTKView(frame: .zero, device: model.gpu.device)
    v.delegate = context.coordinator
    v.isPaused = true
    v.enableSetNeedsDisplay = true
    v.clearColor = MTLClearColor(red: 0.025, green: 0.04, blue: 0.06, alpha: 1)
    model.view = v
    return v
  }
  func updateNSView(_ view: MTKView, context: Context) {}
}
