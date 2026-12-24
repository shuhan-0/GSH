import AppKit
import ApplicationServices

func axRead(_ e: AXUIElement, _ name: String) -> CFTypeRef? {
  var v: CFTypeRef?
  guard AXUIElementCopyAttributeValue(e, name as CFString, &v) == .success else { return nil }
  return v
}
func axString(_ e: AXUIElement, _ name: String) -> String {
  String(((axRead(e, name) as? String) ?? "").prefix(180))
}
func axElement(_ e: AXUIElement, _ name: String) -> AXUIElement? {
  guard let v = axRead(e, name), CFGetTypeID(v) == AXUIElementGetTypeID() else { return nil }
  return (v as! AXUIElement)
}
func axRect(_ e: AXUIElement) -> CGRect? {
  var pt = CGPoint.zero
  var sz = CGSize.zero
  guard let a = axRead(e, kAXPositionAttribute), let b = axRead(e, kAXSizeAttribute),
    CFGetTypeID(a) == AXValueGetTypeID(), CFGetTypeID(b) == AXValueGetTypeID(),
    AXValueGetValue(a as! AXValue, .cgPoint, &pt), AXValueGetValue(b as! AXValue, .cgSize, &sz)
  else { return nil }
  return CGRect(origin: pt, size: sz)
}

