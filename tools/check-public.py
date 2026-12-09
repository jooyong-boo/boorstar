"""Check tracked content or a packaged app without printing matching values."""
import pathlib
import re
import subprocess
import sys

PATTERNS = [
    rb"AGE-SECRET-KEY-1[0-9A-Z]{50,}",
    rb"-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----",
    rb"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-(?:ant-|proj-)?[A-Za-z0-9_-]{24,})",
]
FORBIDDEN = {'.env', 'credentials.json', 'auth.json', 'installation.json',
             'boorstar-install.json', 'harness-metrics.jsonl', 'me.md'}
paths = ([p for p in pathlib.Path(sys.argv[1]).rglob('*') if p.is_file()]
         if len(sys.argv) > 1 else
         [pathlib.Path(p) for p in subprocess.check_output(['git', 'ls-files', '--cached', '--others', '--exclude-standard', '-z']).decode().split('\0') if p])
failed = []
for path in paths:
    if (path.name in FORBIDDEN or path.name.startswith('.env.') or 'history-sync' in path.parts
            or path.name.endswith(('.sqlite3', '.sqlite3-shm', '.sqlite3-wal'))):
        failed.append(str(path))
        continue
    data = path.read_bytes()
    if any(re.search(pattern, data) for pattern in PATTERNS):
        failed.append(str(path))
if failed:
    print('공개 금지 파일 또는 시크릿 패턴 감지 (값은 표시하지 않음):')
    print('\n'.join(failed))
    sys.exit(1)
print(f'공개 파일 검사 통과: {len(paths)}개 (패턴 검사이며 완전한 보증은 아님)')
