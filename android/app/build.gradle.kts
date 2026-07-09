plugins {
    id("com.android.application")
}

android {
    namespace = "io.github.shadowcast.player"
    compileSdk = 36

    defaultConfig {
        applicationId = "io.github.shadowcast.player"
        minSdk = 29
        targetSdk = 36
        versionCode = 1
        versionName = "0.1.0"
        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            // Release signing is wired up in the CI/release phase; until then
            // assembleRelease produces an unsigned APK (use assembleDebug for
            // local installs).
        }
        debug {
            ndk {
                // Add x86_64 on top of the default arm64-v8a so debug builds
                // install on the standard Android Studio emulator image.
                abiFilters += listOf("x86_64")
            }
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

// Build the Rust cdylib into jniLibs before packaging. Plain Exec task — no
// third-party Gradle plugin needed.
val cargoBuild = tasks.register<Exec>("cargoBuild") {
    workingDir = rootDir.parentFile // repo root
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-t", "x86_64",
        "-P", "29",
        // oboe (cpal's Android backend) is C++; link libc++_shared and copy
        // it into jniLibs so dlopen can resolve __cxa_* symbols at runtime.
        "--link-libcxx-shared",
        "-o", file("src/main/jniLibs").absolutePath,
        "build", "--release",
        "--manifest-path", "shadowcast-android/Cargo.toml",
    )
}
tasks.named("preBuild") {
    dependsOn(cargoBuild)
}
