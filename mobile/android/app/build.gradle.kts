import java.util.Properties

plugins {
    alias(libs.plugins.android.application)
    alias(libs.plugins.compose.compiler)
}

val repository = rootDir.resolve("../..").canonicalFile
val core = repository.resolve("target/mobile/android")

/** The version of the whole project, `major.minor.patch`. */
val projectVersion = providers.fileContents(layout.projectDirectory.file(repository.resolve("Cargo.toml").path)).asText.map { toml ->
    Regex("""\[workspace\.package][^\[]*?\nversion *= *"(\d+\.\d+\.\d+)"""").find(toml)?.groupValues?.get(1)
        ?: error("no version in Cargo.toml")
}

/** Names the properties file with the release key; see README.md. */
val signingFile = providers.environmentVariable("SSHR_ANDROID_SIGNING")
    .orElse(providers.systemProperty("user.home").map { "$it/sshr-signing-android/signing.properties" })
val signing = Properties().apply {
    val text = providers.fileContents(layout.projectDirectory.file(signingFile)).asText.orNull
    if (text != null) load(text.reader())
}

android {
    namespace = "com.sshr.android"
    compileSdk {
        version = release(37) { minorApiLevel = 2 }
    }

    defaultConfig {
        applicationId = "com.sshr.android"
        // At least API_LEVEL in scripts/build-mobile-android.sh; the generated Kotlin API needs 28.
        minSdk = 28
        targetSdk = 37
        versionName = projectVersion.get()
        versionCode = projectVersion.get().split(".").fold(0) { code, part -> code * 1000 + part.toInt() }
        ndk {
            // The ABIs scripts/build-mobile-android.sh builds.
            abiFilters += listOf("arm64-v8a", "x86_64")
        }
    }

    signingConfigs {
        create("release") {
            if (signing.isNotEmpty()) {
                storeFile = file(signing.getProperty("storeFile"))
                storePassword = signing.getProperty("storePassword")
                keyAlias = signing.getProperty("keyAlias")
                keyPassword = signing.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
            signingConfig = signingConfigs.getByName("release")
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    sourceSets.getByName("main") {
        kotlin.directories += core.resolve("kotlin").path
        jniLibs.directories += core.resolve("jniLibs").path
    }

    testOptions {
        unitTests.isReturnDefaultValues = true
    }

    lint {
        warningsAsErrors = true
        // Updates are made on purpose, not whenever a new version appears.
        disable += listOf("GradleDependency", "NewerVersionAvailable", "AndroidGradlePluginVersion", "OldTargetApi")
    }
}

/** Builds crates/mobile-core and its Kotlin API. */
val buildCore = tasks.register<Exec>("buildCore") {
    inputs.files(
        fileTree(repository.resolve("crates/mobile-core")) { include("src/**", "Cargo.toml", "uniffi.toml") },
        fileTree(repository.resolve("crates/proto")) { include("src/**", "Cargo.toml") },
        repository.resolve("Cargo.lock"),
        repository.resolve("Cargo.toml"),
        repository.resolve("scripts/build-mobile-android.sh"),
        repository.resolve("scripts/common.sh"),
    )
    outputs.dirs(core.resolve("jniLibs"), core.resolve("kotlin"))
    workingDir = repository
    commandLine("scripts/build-mobile-android.sh")
}

tasks.named("preBuild") { dependsOn(buildCore) }

val checkSigning = tasks.register("checkSigning") {
    val configured = signing.isNotEmpty()
    val path = signingFile.get()
    doLast {
        if (!configured) {
            throw GradleException(
                "没有找到 release 签名配置：$path\n" +
                    "请把签名密钥库和 signing.properties 放到这个位置，或用环境变量 SSHR_ANDROID_SIGNING 指定，" +
                    "格式见 mobile/android/README.md。只想试运行时用 assembleDebug。",
            )
        }
    }
}

tasks.configureEach {
    if (name == "preReleaseBuild") dependsOn(checkSigning)
}

dependencies {
    implementation(project(":terminal-view"))
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.material3)
    implementation(libs.androidx.activity.compose)
    implementation(variantOf(libs.jna) { artifactType("aar") })

    testImplementation(libs.junit)
    testImplementation(libs.json)
}
