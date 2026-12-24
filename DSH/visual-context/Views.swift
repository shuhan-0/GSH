// Render both images from the same virtual-page screenshot. No GUI.
import CoreGraphics
import Foundation
import ImageIO
import UniformTypeIdentifiers

func render(_ image: CGImage, edge: Int) -> Data? {
    let scale = edge == 0 ? 1 : min(1, Double(edge)/Double(max(image.width,image.height)))
    let w = max(1, Int((Double(image.width)*scale).rounded()))
    let h = max(1, Int((Double(image.height)*scale).rounded()))
    guard let context = CGContext(data:nil, width:w, height:h, bitsPerComponent:8, bytesPerRow:0,
        space:CGColorSpace(name:CGColorSpace.sRGB)!, bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue)
    else { return nil }
    context.interpolationQuality = .high
    context.draw(image, in:CGRect(x:0,y:0,width:w,height:h))
    let data = NSMutableData()
    guard let result = context.makeImage(),
          let dest = CGImageDestinationCreateWithData(data,UTType.png.identifier as CFString,1,nil)
    else { return nil }
    CGImageDestinationAddImage(dest,result,nil)
    return CGImageDestinationFinalize(dest) ? data as Data : nil
}
// Chrome and ImageIO can encode identical pixels differently.
func pixels(_ data: Data) -> Data? {
    guard let source = CGImageSourceCreateWithData(data as CFData,nil),
          let image = CGImageSourceCreateImageAtIndex(source,0,nil),
          let context = CGContext(data:nil,width:image.width,height:image.height,bitsPerComponent:8,
             bytesPerRow:image.width*4,space:CGColorSpace(name:CGColorSpace.sRGB)!,
             bitmapInfo:CGImageAlphaInfo.premultipliedLast.rawValue),
          let bytes = context.data else { return nil }
    context.draw(image,in:CGRect(x:0,y:0,width:image.width,height:image.height))
    return Data(bytes:bytes,count:image.height*context.bytesPerRow)
}
if CommandLine.arguments.count == 3, CommandLine.arguments[1] == "equal",
   let offset = Int(CommandLine.arguments[2]) {
    let data = FileHandle.standardInput.readDataToEndOfFile()
    guard offset > 0, offset < data.count, let a = pixels(data.prefix(offset)),
          let b = pixels(data.suffix(from:offset)) else { exit(2) }
    print(a == b ? "1" : "0")
    exit(0)
}
let args = CommandLine.arguments.dropFirst().compactMap { Double($0) }
guard args.count==5, args.allSatisfy({$0.isFinite && $0>=0}), args[4]<=16384,
    let source = CGImageSourceCreateWithData(FileHandle.standardInput.readDataToEndOfFile() as CFData,nil),
    let image = CGImageSourceCreateImageAtIndex(source,0,nil)
else { exit(1) }
let w=Double(image.width), h=Double(image.height)
let box = CGRect(x:args[0]*w,y:args[1]*h,width:args[2]*w,height:args[3]*h)
    .integral.intersection(CGRect(x:0,y:0,width:w,height:h))
guard !box.isEmpty, let part=image.cropping(to:box),
    let overview=render(image,edge:512), let detail=render(part,edge:Int(args[4]))
else { exit(2) }
let header = [Int(box.minX),Int(box.minY),Int(box.width),Int(box.height),overview.count]
let out = FileHandle.standardOutput
out.write(try JSONEncoder().encode(header)+Data([10]))
out.write(overview)
out.write(detail)
