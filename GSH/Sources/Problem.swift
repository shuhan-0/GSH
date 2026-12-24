import Foundation

typealias Object = [String: Any]
func ensure(_ ok: Bool, _ message: String) throws { if !ok { throw Problem(message) } }

struct Problem: LocalizedError {
  var errorDescription: String?
  init(_ message: String) { errorDescription = message }
}
