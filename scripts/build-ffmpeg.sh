#!/usr/bin/env bash
# Builds the ffmpeg that ships inside the installer: version 8.1 with what Clips uses, a fifth of the size of a full build.
# Runs on Ubuntu 24.04 and needs: g++-mingw-w64-x86-64-posix nasm cmake pkg-config zstd
set -euo pipefail
out=$(realpath -m "$(dirname "$0")/../src-tauri/bin/ffmpeg-x86_64-pc-windows-msvc.exe"); patch=$(realpath "$(dirname "$0")/ffmpeg.patch")
work=${1:-$(mktemp -d)}; mkdir -p "$work/pkg" "$(dirname "$out")"; cd "$work"
host=x86_64-w64-mingw32; prefix=$work/pkg
export CC=$host-gcc-posix CXX=$host-g++-posix PKG_CONFIG_LIBDIR=$prefix/lib/pkgconfig

get() { # name, sha256, url
  [ -d "$1" ] && return
  curl -sfL --retry 5 --retry-all-errors -o "$1.tar" "$3"
  echo "$2  $1.tar" | sha256sum -c --quiet
  mkdir "$1"; tar xf "$1.tar" -C "$1" $([[ $3 == *.zst ]] || echo --strip-components=1)
}
debian=https://snapshot.debian.org/archive/debian/20261201T000000Z/pool/main
get ffmpeg b072aed6871998cce9b36e7774033105ca29e33632be5b6347f3206898e0756a https://ffmpeg.org/releases/ffmpeg-8.1.tar.xz
# Older headers than the newest on purpose: they also work with graphics drivers from 2023.
get nvenc 0ca1a0c85b149646fa6ce4d600584507fdccf5a23d58e668d8701e89cee0c3fb $debian/n/nv-codec-headers/nv-codec-headers_12.1.14.0.orig.tar.xz
get amf 4c50a2e8293dfd3e3f628ccabaf64872ebaa8ff1cc3a16c1ec25220b86b4ac8b https://repo.msys2.org/mingw/mingw64/mingw-w64-x86_64-amf-headers-1.5.0-1-any.pkg.tar.zst
get vpl f8ae41f05e2b36b4cd75d9984e3c604fc2005cc94affd2bad3f4da566d63b950 $debian/libv/libvpl/libvpl_2.17.0.orig.tar.xz
get zlib 60dd315c07f616887caa029408308a018ace66e3d142726a97db164b3b8f69fb $debian/z/zlib/zlib_1.3.dfsg+really1.3.1.orig.tar.gz
get freetype 0550350666d427c74daeb85d5ac7bb353acba5f76956395995311a9c6f063289 https://download.savannah.gnu.org/releases/freetype/freetype-2.13.3.tar.xz
get harfbuzz 620e3468faec2ea8685d32c46a58469b850ef63040b3565cde05959825b48227 $debian/h/harfbuzz/harfbuzz_10.2.0.orig.tar.xz
if [ ! -d x264 ]; then
  git init -q x264
  git -C x264 fetch -q --depth 1 https://code.videolan.org/videolan/x264.git b35605ace3ddf7c1a5d67a2eb553f034aef41d55
  git -C x264 checkout -q FETCH_HEAD
fi

make -s -C nvenc PREFIX="$prefix" install
mkdir -p "$prefix/include" "$prefix/lib/pkgconfig"; cp -r amf/mingw64/include/AMF "$prefix/include/"
(cd x264; ./configure --host=$host --cross-prefix=$host- --prefix="$prefix" --enable-static --disable-cli --disable-opencl --bit-depth=8 >/dev/null; make -sj"$(nproc)" install-lib-static)
(cd zlib; $CC -O3 -c {adler32,compress,crc32,deflate,inffast,inflate,inftrees,trees,uncompr,zutil}.c; $host-ar rcs "$prefix/lib/libz.a" ./*.o; cp zlib.h zconf.h "$prefix/include/")
cmake -S vpl -B vpl/b -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_RC_COMPILER=$host-windres -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" -DCMAKE_INSTALL_LIBDIR=lib \
  -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF -DINSTALL_DEV=ON >/dev/null
cmake --build vpl/b -j"$(nproc)" --target install >/dev/null
(cd freetype; ./configure --host=$host --prefix="$prefix" --disable-shared --with-{zlib,bzip2,png,harfbuzz,brotli}=no >/dev/null; make -sj"$(nproc)" >/dev/null; make -s install >/dev/null)
# HarfBuzz comes as one big file, too.
$CXX -O2 -fno-exceptions -fno-rtti -DHAVE_FREETYPE -I"$prefix/include/freetype2" -c harfbuzz/src/harfbuzz.cc -o hb.o
$host-ar rcs "$prefix/lib/libharfbuzz.a" hb.o; mkdir -p "$prefix/include/harfbuzz"; cp harfbuzz/src/hb*.h "$prefix/include/harfbuzz/"
printf 'Name: harfbuzz\nDescription: text\nVersion: 10.2.0\nRequires: freetype2\nLibs: -L%s/lib -lharfbuzz -lstdc++\nCflags: -I%s/include/harfbuzz\n' "$prefix" "$prefix" > "$prefix/lib/pkgconfig/harfbuzz.pc"

# Everything Clips asks ffmpeg for. A new filter or format in the app has to be added here, the tests on Windows notice.
# rv40 is only here because h264 shares a table with it.
list() { local IFS=,; echo "$*"; }
cd ffmpeg
patch -sNp1 < "$patch"
./configure --arch=x86_64 --target-os=mingw32 --cross-prefix=$host- --cc=$CC --cxx=$CXX --pkg-config=pkg-config --pkg-config-flags=--static \
  --extra-cflags="-I$prefix/include" --extra-ldflags="-L$prefix/lib -static -Wl,--gc-sections" --extra-libs=-lstdc++ --extra-version=clips \
  --enable-gpl --disable-autodetect --disable-debug --disable-doc --disable-ffplay --disable-ffprobe --enable-w32threads \
  --enable-d3d11va --enable-dxva2 --enable-mediafoundation --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl \
  --enable-libx264 --enable-zlib --enable-libfreetype --enable-libharfbuzz \
  --disable-hwaccels --disable-protocols --enable-protocol=file,pipe,tcp --disable-devices --enable-indev=gdigrab,lavfi \
  --disable-encoders --enable-encoder=$(list {h264,hevc}_{nvenc,amf,qsv,mf} libx264 aac pcm_s16le rawvideo wrapped_avframe mjpeg png gif) \
  --disable-muxers --enable-muxer=$(list mpegts mp4 mov ipod rawvideo image2 gif wav null) \
  --disable-demuxers --enable-demuxer=$(list mov mpegts matroska wav mp3 aac ogg flac gif image2 image_{png,jpeg}_pipe rawvideo pcm_s16le) \
  --disable-decoders --enable-decoder=$(list h264 hevc rv40 rawvideo wrapped_avframe mjpeg png gif aac mp3 mp3float opus vorbis flac alac \
    pcm_{u8,s16le,s16be,s24le,s24be,s32le,s32be,f32le,f64le,alaw,mulaw} adpcm_{ms,ima_wav}) \
  --disable-filters --enable-filter=$(list ddagrab scale_d3d11 hwdownload hwmap hwupload format aformat null anull copy acopy trim atrim setpts asetpts \
    split asplit fps scale setsar setdar setparams crop pad vstack tile concat drawtext palettegen paletteuse \
    pan aresample amix volume atempo alimiter anullsrc testsrc2 color realtime sine bandpass volumedetect) >/dev/null
make -sj"$(nproc)" ffmpeg.exe
$host-strip ffmpeg.exe -o "$out"
ls -l "$out"
