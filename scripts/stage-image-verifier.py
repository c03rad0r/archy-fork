#!/usr/bin/env python3
"""Stage only approved public trust material into an unpublished signed-runtime tree."""
import argparse
from pathlib import Path
import shutil
from image_verifier_inputs import validate
p=argparse.ArgumentParser(description=__doc__)
p.add_argument('--binary',type=Path,required=True)
p.add_argument('--architecture',choices=('amd64','arm64'),required=True)
p.add_argument('--dest',type=Path,required=True)
a=p.parse_args()
key=Path(__file__).resolve().parents[1]/'image-recipe/configs/cosign.pub'
validate(a.binary,key,a.architecture)
base=a.dest/'archipelago-runtime'
for source,relative in ((a.binary,'bin/cosign'),(key,'image-recipe/configs/cosign.pub')):
    target=base/relative
    target.parent.mkdir(parents=True,exist_ok=True)
    if target.is_symlink(): raise ValueError('refuse staging through symlink')
    shutil.copyfile(source,target)
    target.chmod(0o644)
validate(base/'bin/cosign',base/'image-recipe/configs/cosign.pub',a.architecture)
