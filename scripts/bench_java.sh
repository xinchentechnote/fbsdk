#!/bin/sh
# Java 绑定层基准（JMH）：构建 jni cdylib → 编译 test classpath → java 直启 JMH。
#
# 不用 exec:java——它在 Maven 自身 JVM 内运行，JMH fork 子 JVM 时拿不到真实
# test classpath（ForkedMain ClassNotFound）；此处以真实 java 进程启动主控，
# fork 出的子 JVM 继承同一 classpath，行为与 `java -jar benchmarks.jar` 一致，
# 且基准类留在 test classpath、主 jar 保持纯净。
#
# 用法：
#   ./scripts/bench_java.sh                     # 全部基准
#   ./scripts/bench_java.sh req                 # JMH 正则过滤（如 req|flood）
#   ./scripts/bench_java.sh -f 2 -wi 3 ...      # 参数原样透传 JMH
set -eu
cd "$(dirname "$0")/.."

case "$(uname -s)" in
    Linux*) LIB=libfbsdk_ffi.so ;;
    Darwin*) LIB=libfbsdk_ffi.dylib ;;
    *) echo "unsupported os: $(uname -s)" >&2; exit 1 ;;
esac

cargo build --release -p fbsdk-ffi --features jni
mvn -q -f java/pom.xml test-compile dependency:build-classpath -Dmdep.outputFile=target/cp.txt

# java.library.path：FbTraderApi 静态块走 loadLibrary 按名加载，须能搜到 cdylib；
# JMH fork 子 JVM 不继承父进程 -D，经 -jvmArgs 下发（置于 "$@" 前可被用户覆盖）。
# 兜底绝对路径加载见 BenchNative。
exec java -cp "java/target/test-classes:java/target/classes:$(cat java/target/cp.txt)" \
    org.openjdk.jmh.Main \
    -jvmArgs "-Djava.library.path=$PWD/target/release" \
    "$@"
