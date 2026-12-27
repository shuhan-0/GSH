"""Bundle the native Studio build with the stdio tools. Use only the runtime files."""
from pathlib import Path
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED
import sys

root = Path(__file__).resolve().parents[1]
release = Path(sys.argv[1]) if len(sys.argv) == 2 else root / 'build/release'
app = 'GSH Studio.app/Contents/'
main = app + 'MacOS/GSHInspector'
files = {'README.md': root / 'GSH/Docs/Install.md', 'Context.md': root / 'GSH/Docs/Context.md'}
files['Windows.md'] = root / 'GSH/Docs/Windows.md'
files['gsh-mcp'] = release / 'gsh-mcp'
for path in (main, app+'Info.plist', app+'Resources/Canvas.metal', app+'_CodeSignature/CodeResources'):
    files[path] = release / path
executables = {main, 'gsh-mcp'}

def arch(file):
    with file.open('rb') as f:
        head = f.read(8)
    if head[:4] != bytes.fromhex('cffaedfe'):
        raise ValueError(f'Expected a 64-bit Mach-O executable in {file}')
    return {0x100000c: 'arm64', 0x1000007: 'x64'}[int.from_bytes(head[4:], 'little')]

architectures = {arch(files[p]) for p in executables}
if len(architectures) != 1:
    raise ValueError('Inconsistent architectures across native helpers')
dest = release / f'GSH-macOS-{architectures.pop()}.zip'
with ZipFile(dest.with_suffix('.tmp'), 'w') as z:
    for name, path in sorted(files.items()):
        entry = ZipInfo(name)
        entry.create_system = 3
        entry.external_attr = (0o100755 if name in executables else 0o100644) << 16
        z.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
dest.with_suffix('.tmp').replace(dest)
print(dest)
