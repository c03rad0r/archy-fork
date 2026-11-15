#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d /tmp/qortal-class-reproduce.XXXXXX)
trap 'rm -rf "$work"' EXIT HUP INT TERM

check() {
    printf '%s  %s\n' "$1" "$2" | sha256sum -c -
}

check a5fbe763645a53995565c9cb93491e024384431ee29eee38a4146b6a13ed2e87 "$root/inputs/qortal-v6.1.9-official.jar"
check e26935ea4069dcd058904d556e036ab95a2f9debbb02626535a963e6cadf8abc "$root/source/qortal-v6.1.9-source.tar.gz"
check 3972dc9744f6499f0f9b2dbf76696f2ae7ad8af9b23dde66d6af86c9dfb36986 "$root/source/QORTAL-LICENSE-GPL-3.0.txt"
check 7fccb0afc2113abe19af0e1fa2e70cb7a61fbd8c410ad372e4e9d28ef31ae0c8 "$root/source/empty-cache.patch"
check 69d1075c36aa6203475ece5e305f8184f5ea6dcaf185babb9df22db2ccd70e01 /usr/lib/jvm/java-21-openjdk-amd64/bin/javac

mkdir -p "$work/source" "$work/classes"
tar -xzf "$root/source/qortal-v6.1.9-source.tar.gz" -C "$work/source"
upstream="$work/source/qortal-v6.1.9/src/main/java/org/qortal/controller/arbitrary/ArbitraryDataCacheManager.java"
check 6f9e5c6b615bbc9d4bf519c305b253597d1dada5da502fa8ed2446fe074883a4 "$upstream"
(cd "$work/source/qortal-v6.1.9" && patch --batch --fuzz=0 -p1 < "$root/source/empty-cache.patch")
check 43016bd596edc7d61a6b5ed5e2824e6bc736dc49d1e3b4e9bfffd42172058061 "$upstream"

/usr/lib/jvm/java-21-openjdk-amd64/bin/javac \
    -proc:none --release 17 \
    -cp "$root/inputs/qortal-v6.1.9-official.jar" \
    -d "$work/classes" "$upstream"

class="$work/classes/org/qortal/controller/arbitrary/ArbitraryDataCacheManager.class"
check 5fea2e7a6b61ec840fcc252e89032df26bdb84601e819932794e033d68d21c54 "$class"
cmp "$class" "$root/inputs/ArbitraryDataCacheManager.class"
printf 'PASS exact replacement class reproduced\n'
