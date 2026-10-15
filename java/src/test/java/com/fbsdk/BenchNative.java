package com.fbsdk;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.List;
import java.util.Locale;

/**
 * 基准用原生库加载器：按绝对路径 {@code System.load}，随后 {@code FbTraderApi}
 * 静态块的 {@code loadLibrary} 同名已加载，自动 no-op。
 *
 * <p>JMH fork 出的子 JVM 不继承 {@code -D} 系统属性，故解析顺序为：
 * 显式属性 {@code fbsdk.native.lib} → 仓库根运行（scripts/bench_java.sh 的情形）
 * → java/ 目录运行；首个存在者胜出。须先
 * {@code cargo build --release -p fbsdk-ffi --features jni}。
 */
final class BenchNative {
    private BenchNative() {}

    static {
        String os = System.getProperty("os.name", "").toLowerCase(Locale.ROOT);
        String name;
        if (os.contains("mac") || os.contains("darwin")) {
            name = "libfbsdk_ffi.dylib";
        } else if (os.contains("win")) {
            name = "fbsdk_ffi.dll";
        } else {
            name = "libfbsdk_ffi.so";
        }
        List<String> candidates = new ArrayList<>();
        String prop = System.getProperty("fbsdk.native.lib");
        if (prop != null) {
            candidates.add(prop);
        }
        candidates.add("target/release/" + name);
        candidates.add("../target/release/" + name);
        Path found = candidates.stream()
                .map(Path::of)
                .filter(Files::exists)
                .findFirst()
                .orElseThrow(() -> new IllegalStateException(
                        "找不到原生库 " + name + "；先执行 cargo build --release "
                                + "-p fbsdk-ffi --features jni"));
        System.load(found.toAbsolutePath().toString());
    }

    /** 触发静态初始化（加载原生库）。 */
    static void load() {}
}
