#!/usr/bin/env python3
"""Stage approved public trust material into an unpublished signed-runtime tree.

cosign-native.sh is an ELF, not a shell script: this compatibility filename lets
.26's existing signed scripts transaction grant execute mode and roll it back.
The native architecture and exact reviewed digest, never the suffix, admit it.
"""
import argparse
from pathlib import Path
import shutil
from image_verifier_inputs import validate
p=argparse.ArgumentParser(description=__doc__)
p.add_argument('--binary',type=Path,required=True)
p.add_argument('--architecture',choices=('amd64','arm64'),required=True)
p.add_argument('--dest',type=Path,required=True)
a=p.parse_args()
key=Path(__file__).resolve().parents[1]/'scripts/cosign.pub'
validate(a.binary,key,a.architecture)
base=a.dest/'archipelago-runtime'
for source,relative in ((a.binary,'scripts/cosign-native.sh'),(key,'scripts/cosign.pub')):
    target=base/relative
    target.parent.mkdir(parents=True,exist_ok=True)
    if target.is_symlink(): raise ValueError('refuse staging through symlink')
    shutil.copyfile(source,target)
    target.chmod(0o644)
validate(base/'scripts/cosign-native.sh',base/'scripts/cosign.pub',a.architecture)
