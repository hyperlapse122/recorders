import javax.inject.Inject
import org.gradle.process.ExecOperations

plugins {
    id("com.android.application") version "9.5.3"
    id("org.jetbrains.kotlin.plugin.compose") version "2.5.0"
}

// `-Psimulated` builds the example with a recorder that exists only in memory.
val simulated = providers.gradleProperty("simulated").isPresent
val oldestAndroid = 29 // `WifiNetworkSpecifier`

android {
    namespace = "dev.h82.recorders.example"
    compileSdk = 37
    ndkVersion = "29.0.14206865"
    defaultConfig {
        applicationId = "dev.h82.recorders.example"
        minSdk = oldestAndroid
        // From 37 on, an application also has to ask for ACCESS_LOCAL_NETWORK
        // before it can reach a recorder's Wi-Fi network.
        targetSdk = 36
        // JNA brings more ABIs than `BuildBindings` builds.
        ndk.abiFilters += listOf("arm64-v8a", "x86_64")
        versionCode = 1
        versionName = "1.0"
        if (simulated) applicationIdSuffix = ".simulated"
    }
    buildFeatures { compose = true }
    buildTypes {
        release {
            isMinifyEnabled = true
            proguardFiles(getDefaultProguardFile("proguard-android-optimize.txt"), "proguard-rules.pro")
        }
    }
    sourceSets["main"].kotlin.directories.add(if (simulated) "src/simulated/kotlin" else "src/device/kotlin")
    testOptions.unitTests.isIncludeAndroidResources = true
}

/** Builds the application's Rust crate for each ABI, and generates its Kotlin bindings. */
abstract class BuildBindings @Inject constructor(private val processes: ExecOperations) : DefaultTask() {
    @get:Internal abstract val crate: DirectoryProperty
    @get:Internal abstract val ndk: DirectoryProperty
    @get:Internal abstract val features: ListProperty<String>
    @get:Internal abstract val oldestAndroid: Property<Int>
    @get:OutputDirectory abstract val libraries: DirectoryProperty
    @get:OutputDirectory abstract val kotlin: DirectoryProperty

    init {
        // Cargo knows better what changed.
        outputs.upToDateWhen { false }
    }

    @TaskAction
    fun build() {
        val clang = ndk.get().dir("toolchains/llvm/prebuilt").asFile.listFiles()!!.single().resolve("bin")
        for ((abi, target) in targets) {
            val linker = clang.resolve("$target${oldestAndroid.get()}-clang").path
            val variable = target.uppercase().replace('-', '_')
            val lower = target.replace('-', '_')
            cargo(
                "build", "--target", target,
                environment = mapOf(
                    "CARGO_TARGET_${variable}_LINKER" to linker,
                    // The TLS library of the Plaud driver contains C code.
                    "CC_$lower" to linker,
                    "AR_$lower" to clang.resolve("llvm-ar").path,
                ),
            )
            library(target).copyTo(libraries.file("$abi/${library(target).name}").get().asFile, overwrite = true)
        }
        kotlin.get().asFile.deleteRecursively()
        cargo(
            "run", "--bin", "uniffi-bindgen", "--features", "bindgen", "--",
            "generate", library(targets.values.first()).path,
            "--language", "kotlin", "--no-format", "--out-dir", kotlin.get().asFile.path,
        )
    }

    private fun library(target: String) =
        crate.file("target/$target/release/libapp_bindings.so").get().asFile

    private fun cargo(command: String, vararg arguments: String, environment: Map<String, String> = emptyMap()) {
        processes.exec {
            workingDir(crate)
            environment(environment)
            environment("CARGO_TARGET_DIR", crate.dir("target").get().asFile.path)
            val chosen = features.get().flatMap { listOf("--features", it) }
            commandLine(listOf("cargo", command, "--release", "--locked") + chosen + arguments)
        }
    }

    private companion object {
        val targets = mapOf("arm64-v8a" to "aarch64-linux-android", "x86_64" to "x86_64-linux-android")
    }
}

val buildBindings = tasks.register<BuildBindings>("buildBindings") {
    crate = layout.projectDirectory.dir("../../bindings")
    ndk = androidComponents.sdkComponents.ndkDirectory
    features = if (simulated) listOf("simulated") else emptyList()
    oldestAndroid = android.defaultConfig.minSdk
}

androidComponents.onVariants { variant ->
    variant.sources.jniLibs?.addGeneratedSourceDirectory(buildBindings, BuildBindings::libraries)
    variant.sources.kotlin?.addGeneratedSourceDirectory(buildBindings, BuildBindings::kotlin)
}

dependencies {
    // The generated bindings need these two.
    implementation("net.java.dev.jna:jna:5.19.1@aar")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.11.0")

    implementation(platform("androidx.compose:compose-bom:2026.09.00"))
    implementation("androidx.activity:activity-compose:1.13.1")
    implementation("androidx.compose.material3:material3")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.11.1")

    testImplementation("junit:junit:4.13.2")
    testImplementation("org.jetbrains.kotlinx:kotlinx-coroutines-test:1.11.0")
    testImplementation("org.mockito:mockito-core:5.25.0")
    testImplementation("org.robolectric:robolectric:4.18.1")
}
