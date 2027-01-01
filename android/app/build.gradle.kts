import java.io.File
import java.util.Properties
import org.gradle.api.GradleException

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("org.jetbrains.kotlin.plugin.compose")
}

fun resolveWorkspaceVersion(cargoToml: File): String {
    if (!cargoToml.isFile) {
        throw GradleException("Workspace Cargo.toml not found at ${cargoToml.absolutePath}")
    }
    var inWorkspacePackage = false
    val sectionRegex = Regex("""^\[(.+)]$""")
    val versionRegex = Regex("""^version\s*=\s*"([^"]+)"\s*$""")
    for (rawLine in cargoToml.readLines()) {
        val line = rawLine.substringBefore('#').trim()
        if (line.isEmpty()) continue
        val sectionMatch = sectionRegex.matchEntire(line)
        if (sectionMatch != null) {
            inWorkspacePackage = sectionMatch.groupValues[1].trim() == "workspace.package"
            continue
        }
        if (inWorkspacePackage) {
            val verMatch = versionRegex.matchEntire(line)
            if (verMatch != null) {
                return verMatch.groupValues[1]
            }
        }
    }
    throw GradleException("Failed to extract [workspace.package] version from ${cargoToml.absolutePath}")
}

val semverRegex = Regex("""^(\d+)\.(\d+)\.(\d+)(-[A-Za-z0-9.]+)?$""")
val resolvedVersionName = System.getenv("APP_VERSION")
    ?.trim()
    ?.takeIf { it.isNotEmpty() }
    ?: resolveWorkspaceVersion(rootProject.file("../Cargo.toml"))
val semverMatch = semverRegex.matchEntire(resolvedVersionName)
    ?: throw GradleException("Invalid APP_VERSION / Cargo.toml semver: '$resolvedVersionName'")
val resolvedVersionCode = (
    semverMatch.groupValues[1].toInt() * 10_000 +
        semverMatch.groupValues[2].toInt() * 100 +
        semverMatch.groupValues[3].toInt()
    ).coerceAtLeast(2)

android {
    namespace = "com.lanremote.app"
    compileSdk = 37

    defaultConfig {
        applicationId = "com.lanremote.app"
        minSdk = 31
        targetSdk = 36
        versionCode = resolvedVersionCode
        versionName = resolvedVersionName

        ndk {
            abiFilters += "arm64-v8a"
        }
    }

    val keystoreProps = Properties()
    val keystorePropsFile = rootProject.file("keystore.properties")
    if (keystorePropsFile.isFile) {
        keystorePropsFile.inputStream().use { keystoreProps.load(it) }
    }
    val releaseStorePath = keystoreProps.getProperty("storeFile")
        ?: System.getenv("LANREMOTE_KEYSTORE_PATH")
    val releaseStorePassword = keystoreProps.getProperty("storePassword")
        ?: System.getenv("LANREMOTE_STORE_PASSWORD")
    val releaseKeyAlias = keystoreProps.getProperty("keyAlias")
        ?: System.getenv("LANREMOTE_KEY_ALIAS")
    val releaseKeyPassword = keystoreProps.getProperty("keyPassword")
        ?: System.getenv("LANREMOTE_KEY_PASSWORD")
    val resolvedStoreFile = releaseStorePath?.takeIf { it.isNotBlank() }?.let { path ->
        val f = File(path)
        if (f.isAbsolute) f else rootProject.file(path)
    }

    signingConfigs {
        if (resolvedStoreFile != null &&
            resolvedStoreFile.isFile &&
            !releaseStorePassword.isNullOrBlank() &&
            !releaseKeyAlias.isNullOrBlank() &&
            !releaseKeyPassword.isNullOrBlank()
        ) {
            create("release") {
                storeFile = resolvedStoreFile
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
            }
        }
    }

    buildTypes {
        release {
            signingConfigs.findByName("release")?.let { signingConfig = it }
            isMinifyEnabled = true
            isShrinkResources = true
            proguardFiles(
                getDefaultProguardFile("proguard-android-optimize.txt"),
                "proguard-rules.pro",
            )
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlin {
        compilerOptions {
            jvmTarget.set(org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17)
        }
    }

    buildFeatures {
        compose = true
        buildConfig = true
    }

    packaging {
        jniLibs {
            // Required for Android 15+ 16KB page-size uncompressed native lib loading.
            useLegacyPackaging = false
        }
        resources {
            excludes += "/META-INF/{AL2.0,LGPL2.1}"
        }
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.09.00"))
    implementation("androidx.core:core-ktx:1.17.0")
    implementation("androidx.activity:activity-compose:1.12.4")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.9.4")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.4")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.4")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.compose.ui:ui-graphics")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.material:material-icons-extended")
    debugImplementation("androidx.compose.ui:ui-tooling")
}
