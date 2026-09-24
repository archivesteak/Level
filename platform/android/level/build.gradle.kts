import org.gradle.api.file.ConfigurableFileCollection
import org.gradle.api.file.DirectoryProperty
import org.gradle.api.provider.ListProperty
import org.gradle.api.provider.Property
import org.gradle.process.ExecOperations
import javax.inject.Inject

plugins {
    alias(libs.plugins.androidLibrary)
    alias(libs.plugins.composeCompiler)
}

android {
    namespace = "com.monogon.level"
    compileSdk = libs.versions.android.compileSdk.get().toInt()
    ndkVersion = libs.versions.android.ndk.get()

    defaultConfig {
        minSdk = libs.versions.android.minSdk.get().toInt()
        consumerProguardFiles("consumer-rules.pro")
        testInstrumentationRunner = "androidx.test.runner.AndroidJUnitRunner"
    }
    buildTypes {
        release {
            // Keep full native symbols in the bundle so Play can symbolicate crashes; the APK gets stripped libs.
            ndk.debugSymbolLevel = "FULL"
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_11
        targetCompatibility = JavaVersion.VERSION_11
    }
    buildFeatures {
        compose = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_11
    }
}

dependencies {
    implementation(platform(libs.compose.bom))
    implementation(libs.compose.ui)
    implementation(libs.compose.foundation)
    implementation(libs.androidx.annotation)
    implementation(libs.androidx.core.ktx)
    implementation(libs.androidx.startup)
    implementation(libs.kotlinx.coroutines.android)
    implementation(libs.okhttp)

    testImplementation(libs.junit)
    androidTestImplementation(libs.androidx.testExt.junit)
    androidTestImplementation(libs.androidx.testRunner)
}

/**
 * Builds the Rust library (`crates/level-ffi`, output `liblevel.so`) for the configured ABIs with cargo-ndk.
 * AGP picks the output up as generated JNI libs, so it runs before the native libs are merged.
 */
abstract class CargoNdkTask @Inject constructor(private val execOperations: ExecOperations) : DefaultTask() {
    @get:InputFiles
    @get:PathSensitive(PathSensitivity.RELATIVE)
    abstract val rustSources: ConfigurableFileCollection

    @get:Input
    abstract val release: Property<Boolean>

    @get:Input
    abstract val abis: ListProperty<String>

    @get:Input
    abstract val minSdk: Property<Int>

    @get:Internal
    abstract val workspaceDir: DirectoryProperty

    @get:Internal
    abstract val ndkDir: DirectoryProperty

    @get:OutputDirectory
    abstract val outputDir: DirectoryProperty

    @TaskAction
    fun build() {
        val out = outputDir.get().asFile
        out.deleteRecursively()
        out.mkdirs()
        val arguments = buildList {
            add("ndk")
            abis.get().forEach { add("-t"); add(it) }
            add("-P"); add(minSdk.get().toString())
            add("-o"); add(out.absolutePath)
            add("build"); add("-p"); add("level-ffi")
            if (release.get()) add("--release")
        }
        val ndk = ndkDir.get().asFile.absolutePath
        execOperations.exec {
            workingDir = workspaceDir.get().asFile
            executable = "cargo"
            args(arguments)
            environment("ANDROID_NDK_HOME", ndk)
            environment("ANDROID_NDK_ROOT", ndk)
        }
    }
}

val rustWorkspace = rootProject.layout.projectDirectory.dir("../..")
val levelAbis = providers.gradleProperty("level.abis").map { it.split(',').map(String::trim).filter(String::isNotEmpty) }

androidComponents {
    onVariants { variant ->
        val taskName = "cargoNdk" + variant.name.replaceFirstChar { it.uppercase() }
        val cargo = tasks.register<CargoNdkTask>(taskName) {
            description = "Builds liblevel.so for ${variant.name} with cargo-ndk."
            rustSources.from(
                rustWorkspace.files("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"),
                rustWorkspace.dir("crates").asFileTree.matching { exclude("**/target/**") },
                rustWorkspace.dir("styles").asFileTree,
                rustWorkspace.dir("assets").asFileTree,
            )
            release.set(variant.buildType == "release")
            abis.set(levelAbis)
            minSdk.set(libs.versions.android.minSdk.get().toInt())
            workspaceDir.set(rustWorkspace)
            ndkDir.set(androidComponents.sdkComponents.ndkDirectory)
            outputDir.set(layout.buildDirectory.dir("rustJniLibs/${variant.name}"))
        }
        variant.sources.jniLibs?.addGeneratedSourceDirectory(cargo, CargoNdkTask::outputDir)
    }
}
