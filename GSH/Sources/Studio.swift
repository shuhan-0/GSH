import SwiftUI

struct Studio: View {
  @ObservedObject var model: Inspector
  @ObservedObject var session: Session

  var body: some View {
    VStack(alignment: .leading, spacing: 14) {
      HStack {
        VStack(alignment: .leading, spacing: 5) {
          Text(model.selected?.owningApplication?.applicationName ?? (model.live ? "已选择窗口" : "手动共享"))
            .font(.headline).lineLimit(1)
          Text(model.live ? model.shape : "DSH 可直接连接应用，无需在这里选窗。")
            .font(.callout).foregroundStyle(.secondary)
        }
        Spacer()
        Button(model.live ? "换窗口…" : "选择窗口…") { model.pick(dsh: true) }
          .disabled(model.picking)
      }
      Divider()
      if model.live {
        HStack(spacing: 14) {
          MetalPreview(model: model)
            .aspectRatio(model.size.width / model.size.height, contentMode: .fit)
            .frame(width: 128, height: 78).background(.black)
            .clipShape(RoundedRectangle(cornerRadius: 5))
          VStack(alignment: .leading, spacing: 4) {
            Text(session.visualGranted ? session.visualRequest : session.online ? "等待 DSH 连接" : session.info)
              .lineLimit(2).truncationMode(.middle)
            if !model.note.isEmpty { Text(model.note).lineLimit(2) }
            if !session.pairing.isEmpty && !session.armed {
              Button("允许本机 CLI 控制 · " + session.pairing) { session.arm() }
            } else if session.armed {
              Text(session.scope == .automatic ? "自动选择前后台输入" : session.scope == .background ? "后台控制" : "前台控制").foregroundStyle(.secondary)
            }
          }.font(.callout)
        }
        HStack {
          Toggle("应用音频", isOn: Binding(get: {model.soundOn}, set: model.setSound))
            .disabled(model.soundChanging)
          Spacer()
          if !session.online { Button("重连") { session.toggle() } }
          Button("停止共享") { model.stop("") }
        }
      } else {
        LabeledContent("屏幕录制", value: CGPreflightScreenCaptureAccess() ? "可用" : "未授权")
        LabeledContent("辅助功能", value: AXIsProcessTrusted() ? "可用" : "未授权")
        Text(model.note.isEmpty ? "手动共享的窗口可由本机同一用户的 CLI 读取。" : model.note)
          .font(.callout).foregroundStyle(.secondary).lineLimit(2)
      }
    }.padding(20).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
  }
}
