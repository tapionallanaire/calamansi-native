import org.gradle.api.file.RelativePath
import java.io.File
import java.net.URL
import java.security.MessageDigest

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

val syncthingApk = "com.github.catfriend1.syncthingfork_release_v2.1.7.0_arm64-v8a.apk"
val syncthingSha256 = "222a7860f2ad21f2bbf4782fcf16c2150b0c1dea60a1aae33f44e2f4d07371c1"
val syncthingJniLibsDir = layout.buildDirectory.dir("syncthingJniLibs")

val fetchSyncthing = tasks.register("fetchSyncthing") {
    val apkFile = layout.buildDirectory.file("tmp/$syncthingApk").get().asFile
    val outDir = syncthingJniLibsDir.get().asFile
    val outSo = File(outDir, "arm64-v8a/libsyncthing.so")
    inputs.property("sha256", syncthingSha256)
    outputs.file(outSo)
    doLast {
        if (!apkFile.isFile) {
            apkFile.parentFile.mkdirs()
            URL("https://github.com/researchxxl/syncthing-android/releases/download/v2.1.7.0/$syncthingApk")
                .openStream().use { input -> apkFile.outputStream().use { output -> input.copyTo(output) } }
        }
        val digest = MessageDigest.getInstance("SHA-256").digest(apkFile.readBytes())
        val sha = digest.joinToString("") { "%02x".format(it) }
        if (sha != syncthingSha256) {
            apkFile.delete()
            throw GradleException("$syncthingApk: SHA-256 $sha, expected $syncthingSha256")
        }
        copy {
            from(zipTree(apkFile)) {
                include("lib/arm64-v8a/libsyncthingnative.so")
                eachFile { relativePath = RelativePath(true, "arm64-v8a", "libsyncthing.so") }
                includeEmptyDirs = false
            }
            into(outDir)
        }
    }
}

// -Pcalamansi.test: a build to try beside the installed app. Its own application ID (so its own data, processes and
// provider), name, link scheme and ports, and it never looks for updates
val testBuild = providers.gradleProperty("calamansi.test").isPresent

android {
    namespace = "org.calamansi.native3ds"
    compileSdk = 35
    // the NDK tools/build_android.py builds with
    ndkVersion = "30.0.16248370"

    // libadrenotools and its hooks, which load a custom Vulkan driver (engine/gpu/src/instance.rs)
    externalNativeBuild {
        cmake {
            path = file("../third_party/libadrenotools/CMakeLists.txt")
        }
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDir(syncthingJniLibsDir)
        }
    }

    defaultConfig {
        applicationId = "org.calamansi.native3ds"
        minSdk = 29
        targetSdk = 35
        versionCode = 200
        versionName = "0.2.0-pokemon-native"
        if (testBuild) {
            applicationIdSuffix = ".test"
            versionNameSuffix = "-test"
        }
        val appName = if (testBuild) "Calamansi Native Test" else "Calamansi Native"
        val linkScheme = if (testBuild) "calamansi3ds-test" else "calamansi3ds"
        manifestPlaceholders += mapOf("appName" to appName, "linkScheme" to linkScheme)
        buildConfigField("boolean", "TEST_BUILD", "$testBuild")
        buildConfigField("String", "APP_NAME", "\"$appName\"")
        buildConfigField("String", "LINK_SCHEME", "\"$linkScheme\"")
        buildConfigField("int", "SYNC_GUI_PORT", if (testBuild) "18389" else "18388")
        buildConfigField("int", "SYNC_LISTEN_PORT", if (testBuild) "22105" else "22104")
        buildConfigField("int", "ROOM_PORT", if (testBuild) "24874" else "24873")
        ndk {
            abiFilters += listOf("arm64-v8a")
        }
        externalNativeBuild {
            cmake {
                arguments += listOf(
                    "-DBUILD_SHARED_LIBS=ON",
                    "-DCMAKE_BUILD_TYPE=Release",
                    "-DANDROID_STL=c++_static",
                    "-DCMAKE_SHARED_LINKER_FLAGS=-Wl,-z,max-page-size=16384",
                )
            }
        }
    }

    buildFeatures {
        buildConfig = true
    }

    androidResources {
        noCompress += listOf("zip")
    }

    packaging {
        jniLibs {
            useLegacyPackaging = true
            // A 32-bit program among the 64-bit libraries, which the strip of these does not know.
            keepDebugSymbols += "**/libnce_runner.so"
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            isShrinkResources = false
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    implementation("androidx.core:core-ktx:1.15.0")
    implementation("androidx.activity:activity:1.8.0")
    implementation("org.apache.commons:commons-compress:1.27.1")
    implementation("org.tukaani:xz:1.10")
    testImplementation("junit:junit:4.13.2")
    testImplementation("org.json:json:20240303") // the one in android.jar only throws in unit tests
}

tasks.named("preBuild") {
    dependsOn(fetchSyncthing)
}
