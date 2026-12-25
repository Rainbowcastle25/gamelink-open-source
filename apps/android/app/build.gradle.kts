plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

// The desktop and agent manifests carry the same release version.
val repoVersion = rootProject.file("../../core/crates/gamelink-agent/Cargo.toml")
    .readLines().first { it.startsWith("version = ") }.substringAfter('"').substringBefore('"')

fun setting(name: String) = providers.environmentVariable(name)
    .orElse(providers.gradleProperty(name)).orNull

val keystorePath = setting("ANDROID_KEYSTORE_PATH")
val keystorePassword = setting("ANDROID_KEYSTORE_PASSWORD")
val uploadAlias = setting("ANDROID_KEY_ALIAS")
val uploadPassword = setting("ANDROID_KEY_PASSWORD")
val signingInputs = listOf(keystorePath, keystorePassword, uploadAlias, uploadPassword)
require(signingInputs.all { it == null } || signingInputs.none { it.isNullOrBlank() }) {
    "Supply all four Android signing settings or omit them for an unsigned build."
}

abstract class PrivacyAssets : DefaultTask() {
    @get:InputFile abstract val policy: RegularFileProperty
    @get:OutputDirectory abstract val output: DirectoryProperty

    @TaskAction fun copyPolicy() {
        policy.get().asFile.copyTo(output.file("PRIVACY.md").get().asFile, overwrite = true)
    }
}

androidComponents.onVariants { variant ->
    val assets = tasks.register<PrivacyAssets>("packagePrivacyFor${variant.name.replaceFirstChar { it.uppercase() }}") {
        policy.set(rootProject.file("../../PRIVACY.md"))
    }
    variant.sources.assets?.addGeneratedSourceDirectory(assets, PrivacyAssets::output)
}

android {
    namespace = "io.gamelink.app"
    compileSdk = 37
    defaultConfig {
        applicationId = "com.ensignenterprises.gamelink"
        minSdk = 26
        targetSdk = 37
        versionCode = setting("ANDROID_VERSION_CODE")?.toInt() ?: 1
        versionName = repoVersion
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk { abiFilters += listOf("arm64-v8a", "x86_64") }
    }
    if (keystorePath != null) {
        val upload = signingConfigs.create("release") {
            storeFile = file(keystorePath)
            storePassword = keystorePassword
            keyAlias = uploadAlias
            keyPassword = uploadPassword
        }
        buildTypes.getByName("release").signingConfig = upload
    }
    buildFeatures { compose = true; buildConfig = true }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    packaging { jniLibs { useLegacyPackaging = false } }
}

dependencies {
    implementation(files("libs/gamelink.aar"))
    implementation(platform("androidx.compose:compose-bom:2026.09.00"))
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui-tooling-preview")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.10.0")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    debugImplementation("androidx.compose.ui:ui-tooling")
    androidTestImplementation("androidx.test:runner:1.7.0")
    androidTestImplementation("androidx.test.ext:junit:1.3.0")
}
