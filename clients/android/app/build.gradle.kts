import org.gradle.process.ExecOperations
import javax.inject.Inject

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.plugin.compose")
}

val externalBuild = providers.environmentVariable("STREETLIGHT_ANDROID_BUILD_DIR")
if (externalBuild.isPresent) layout.buildDirectory.set(file(externalBuild.get()).resolve("app"))
val emulatorAbi = providers.environmentVariable("STREETLIGHT_ANDROID_TEST_X86_64").map { it == "1" }.orElse(false)

android {
    namespace = "dev.streetlight.android"
    compileSdk = 36
    ndkVersion = "28.2.13676358"

    defaultConfig {
        applicationId = "dev.streetlight.android"
        minSdk = 29
        targetSdk = 36
        versionCode = 2
        versionName = "0.2.0-dev"
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
        ndk.abiFilters += "arm64-v8a"
        if (emulatorAbi.get()) ndk.abiFilters += "x86_64"
    }

    buildTypes {
        debug { applicationIdSuffix = ".debug" }
    }

    buildFeatures { compose = true }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

}

abstract class BuildStreetlightRust @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputFiles @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val sources: ConfigurableFileCollection

    @get:InputFile @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val script: RegularFileProperty

    @get:Internal abstract val sdk: DirectoryProperty
    @get:Input abstract val ndkRevision: Property<String>
    @get:Input abstract val includeEmulatorAbi: Property<Boolean>
    @get:LocalState abstract val cargoTarget: DirectoryProperty
    @get:OutputDirectory abstract val jniLibs: DirectoryProperty

    @TaskAction fun build() {
        exec.exec {
            commandLine("bash", script.get().asFile, sdk.get().asFile,
                cargoTarget.get().asFile, jniLibs.get().asFile, includeEmulatorAbi.get())
        }
    }
}

val buildRust by tasks.registering(BuildStreetlightRust::class) {
    val repo = rootProject.layout.projectDirectory.dir("../..").asFile
    script.set(rootProject.layout.projectDirectory.file("build-native.sh"))
    sdk.set(androidComponents.sdkComponents.sdkDirectory)
    ndkRevision.set(android.ndkVersion!!)
    includeEmulatorAbi.set(emulatorAbi)
    cargoTarget.set(layout.buildDirectory.dir("rust"))
    jniLibs.set(layout.buildDirectory.dir("generated/jniLibs"))
    sources.from(fileTree(repo.resolve("crates")) {
        include("client-android-jni/Cargo.toml", "client-android-jni/src/**/*.rs",
            "client-core/Cargo.toml", "client-core/src/**/*.rs",
            "proto/Cargo.toml", "proto/src/**/*.rs")
    }, repo.resolve("Cargo.toml"), repo.resolve("Cargo.lock"), rootProject.file("rust-toolchain.toml"))
}

androidComponents.beforeVariants(androidComponents.selector().withBuildType("release")) {
    if (emulatorAbi.get()) it.enable = false
}

androidComponents.onVariants {
    it.sources.jniLibs?.addGeneratedSourceDirectory(buildRust, BuildStreetlightRust::jniLibs)
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2026.03.01"))
    implementation("androidx.activity:activity-compose:1.13.0")
    implementation("androidx.compose.material3:material3")
    androidTestImplementation("androidx.test:runner:1.5.0")
    androidTestImplementation("androidx.test.ext:junit:1.1.5")
}
