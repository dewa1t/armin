"""Writes the license texts of everything built into armin.exe. Usage: python tools/notices.py <folder>"""
import json, re, shutil, subprocess, sys
from pathlib import Path

TARGET = 'x86_64-pc-windows-msvc'
PERMISSIVE = {'MIT', 'MIT-0', 'Apache-2.0', 'Unicode-3.0', 'Zlib', 'CC0-1.0', 'Unlicense', 'BSD-2-Clause', 'BSD-3-Clause', 'ISC'}
HERE = Path(__file__).parent / 'licenses'
EXTRA = {name: HERE / 'webview2-rs.txt' for name in ('webview2-com', 'webview2-com-macros', 'webview2-com-sys')}  # their packages have no license file

def run(*cmd): return subprocess.run(cmd, check=True, capture_output=True, text=True, encoding='utf-8').stdout

tree = run('cargo', 'tree', '-e', 'normal', '--target', TARGET, '--prefix', 'none', '--locked')
used = {tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()}
packages = json.loads(run('cargo', 'metadata', '--format-version', '1', '--locked', '--filter-platform', TARGET))['packages']

texts, problems = {}, []
for p in packages:
    if (p['name'], 'v' + p['version']) not in used or p['source'] is None: continue
    unknown = set(re.findall(r'[\w.-]+', p['license'] or 'none')) - PERMISSIVE - {'AND', 'OR', 'WITH'}
    files = sorted(f for f in Path(p['manifest_path']).parent.iterdir() if f.is_file() and re.match(r'licen[sc]e|copying|copyright|notice|unlicense', f.name, re.I))
    files = files or [EXTRA[p['name']]] if p['name'] in EXTRA else files
    if unknown or not files: problems.append(f"{p['name']} {p['version']}: license {p['license']}, {len(files)} license files")
    for f in files:
        text = '\n'.join(line.rstrip() for line in f.read_text('utf-8', 'replace').strip().splitlines())
        texts.setdefault(text, []).append(f"{p['name']} {p['version']} ({p['license']})")
if problems: sys.exit('Check these by hand:\n' + '\n'.join(problems))
texts[(HERE / 'webview2-sdk.txt').read_text('utf-8').strip()] = ['Microsoft WebView2 loader']

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
parts = ['Armin contains the packages below. Each license text comes after the names of the packages it covers.\n'
         'The Rust standard library is covered separately in rust-standard-library.html.']
parts += ['\n'.join(sorted(set(names))) + '\n\n' + text for text, names in sorted(texts.items(), key=lambda x: sorted(x[1]))]
(out / 'third-party.txt').write_text(('\n\n' + '=' * 80 + '\n\n').join(parts) + '\n', 'utf-8')
shutil.copy(Path(run('rustc', '--print', 'sysroot').strip()) / 'share/doc/rust/COPYRIGHT-library.html', out / 'rust-standard-library.html')
print(f'{len(texts)} license texts for {len(used) - 1} packages')
