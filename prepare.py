"""Run before docker compose build. Download only pinned inference assets, not training or PyTorch files."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from pathlib import Path
import subprocess
import tarfile
import zipfile

ROOT = Path(__file__).resolve().parent
TINY = 'uezo/maid-k2-3481-tiny-voca/resolve/87afe045b02750fa9777017bde74c116b662bf03'
CHIBI = 'uezo/maid-k2-3481-chibi-tts/resolve/2292b1cd5ee37b0d00de0b29c5b33f7c34a52d25'
YOMI = 'simulacra-inc/chibi-yomi/resolve/d76d99c3c193db5bdd3086cb1723e80fb70749fd'


def native_assets():
    vendor = ROOT / 'native/vendor'
    vendor.mkdir(parents=True, exist_ok=True)
    rev = '5108208f8384fe90f5bcc4cec58a6d9a9b08fb5d'
    wheel = 'https://files.pythonhosted.org/packages/34/35/e7f862dbacbc99fadd9b14a614e49c99bf0f35fd9927a82f096e3de33531/onnxruntime-1.30.0-cp312-cp312-manylinux_2_28_x86_64.whl'
    for name, url, digest in [
        ('chibi.tar.gz', f'https://codeload.github.com/simulacra-inc/chibi-runtime/tar.gz/{rev}', 'e361d35c7c44f2d8e6101f07e676417b743bc7bce8e699441caced16a66c707a'),
        ('ort.whl', wheel, 'fa688e7891a6aa206636fe7372e27ee75fd17713289f6b4fc7b190e0a7de9328'),
    ]:
        dest = vendor / name
        if not dest.exists() or sha256(dest.read_bytes()).hexdigest() != digest:
            subprocess.run(['curl', '-fsSL', '--retry', '3', url, '-o', str(dest)], check=True)
            if sha256(dest.read_bytes()).hexdigest() != digest:
                raise ValueError(f'Checksum mismatch: {name}')
    with tarfile.open(vendor / 'chibi.tar.gz') as archive:
        for member in archive:
            path = member.name.removeprefix(f'chibi-runtime-{rev}/')
            if member.isfile() and (path in ('Cargo.toml', 'LICENSE') or path.startswith('crates/')):
                out = vendor / 'chibi' / path
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(archive.extractfile(member).read())
    with zipfile.ZipFile(vendor / 'ort.whl') as wheel:
        for path in wheel.namelist():
            if path.startswith('onnxruntime/capi/libonnxruntime') or path in ('onnxruntime/LICENSE', 'onnxruntime/ThirdPartyNotices.txt'):
                wheel.extract(path, vendor)


def fetch(repo, path, target, digest):
    if path == 'assets/icon.webp':
        dest = ROOT / 'static/k2.webp'
    else:
        dest = ROOT / target / 'models'
        if repo == YOMI:
            dest /= 'chibi-yomi'
        dest /= path
    if dest.exists() and sha256(dest.read_bytes()).hexdigest() == digest:
        return dest
    dest.parent.mkdir(parents=True, exist_ok=True)
    url = f'https://huggingface.co/{repo}/{path}'
    data = subprocess.check_output(['curl', '-fsSL', '--retry', '3', '--max-time', '90', url])
    if sha256(data).hexdigest() != digest:
        raise ValueError(f'Checksum mismatch: {path}')
    dest.write_bytes(data)
    return dest


if __name__ == '__main__':
    manifest = fetch(TINY, 'SHA256SUMS', 'tiny-voca', '5a6d10de2fb6e9662bcd9408205d86c1d7141faad6a1a9c640f19f7e7631e92c')
    files = []
    for line in manifest.read_text().splitlines():
        digest, path = line.split(maxsplit=1)
        if (path in ('LICENSE', 'NOTICE', 'assets/icon.webp', 'runtime/pypinyin/pinyin_dict.json', 'runtime/pypinyin/phrases_dict.json',
                     'en/phonemizer/lexicon.tsv', 'en/phonemizer/homographs.json', 'en/phonemizer/sources.json') or
                path.startswith(('runtime/dizione/data/', 'licenses/', 'en/phonemizer/LICENSE')) or
                (path.startswith('zh/mandarin/') and path.endswith('.tsv')) or
                path in ('en/onnx/config.json', 'en/onnx/int8.onnx', 'zh/onnx/config.json', 'zh/onnx/int8.onnx')):
            files.append((TINY, path, 'tiny-voca', digest))
    files.extend([
        (CHIBI, 'LICENSE', 'chibi-tts', '36dbd4235ba07efde1f88e70f553403b04a0d964892d21afbcdb28f41bcd3bd8'),
        (CHIBI, 'NOTICE', 'chibi-tts', 'faa38cea7359422f9bafd0509020a09ddfc5954ce08ebed1f5e5b01b908258fc'),
        (CHIBI, 'chibi-runtime/chibi-tts-int8.gguf', 'chibi-tts', '879d457ca7ee1270746beac53f3c5b616d5a0aeac0748196b063f66d0bd028c7'),
        (YOMI, 'chibi-runtime/chibi-yomi-int4.gguf', 'chibi-tts', 'a3257c28c7c8666c9918bcd59e9865098d94382af58bb515198816bade85a873'),
        (YOMI, 'words.tsv', 'chibi-tts', '81fe65501b38d1428b8b23b721163d4cd80a2add9789f30fa1b66f799c0e5c3e'),
    ])
    with ThreadPoolExecutor(6) as pool:
        jobs = [pool.submit(fetch, *file) for file in files]
        for job in jobs:
            job.result()
    native_assets()
    print(f'Verified {len(files)} inference files.')
