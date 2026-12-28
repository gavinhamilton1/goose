plugins {
    id("com.android.application")
    kotlin("android")
    kotlin("plugin.compose")
}

android {
    namespace = "io.github.gavinhamilton1.gosling"
    compileSdk = 36
    ndkVersion = "27.0.12077973"

    defaultConfig {
        applicationId = "io.github.gavinhamilton1.gosling"
        minSdk = 31
        targetSdk = 36
        versionCode = 1
        versionName = "0.1"
        ndk { abiFilters += "arm64-v8a" }
    }

    buildFeatures {
        buildConfig = true
        compose = true
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

androidComponents {
    onVariants { variant ->
        val name = variant.name.replaceFirstChar(Char::uppercase)
        val core = tasks.register<BuildCore>("buildCore$name") {
            script = rootProject.file("build-core.sh")
            buildType = variant.buildType
            ndk = android.ndkDirectory.path
            outputs.upToDateWhen { false } // Cargo decides what needs rebuilding.
        }
        // The Kotlin plugin only picks up generated folders registered as Java.
        variant.sources.java?.addGeneratedSourceDirectory(core, BuildCore::kotlin)
        variant.sources.jniLibs?.addGeneratedSourceDirectory(core, BuildCore::libraries)
    }
}

abstract class BuildCore @Inject constructor(private val exec: ExecOperations) : DefaultTask() {
    @get:InputFile
    abstract val script: RegularFileProperty

    @get:Input
    abstract val buildType: Property<String>

    @get:Input
    abstract val ndk: Property<String>

    @get:OutputDirectory
    abstract val kotlin: DirectoryProperty

    @get:OutputDirectory
    abstract val libraries: DirectoryProperty

    @TaskAction
    fun build() {
        kotlin.get().asFile.deleteRecursively()
        exec.exec {
            commandLine(
                script.get().asFile.path, buildType.get(), ndk.get(),
                kotlin.get().asFile.path, libraries.get().asFile.path,
            )
        }
    }
}

dependencies {
    implementation(platform("androidx.compose:compose-bom:2025.10.01"))
    implementation("androidx.compose.material3:material3")
    implementation("androidx.compose.ui:ui")
    implementation("androidx.activity:activity-compose:1.11.0")
    implementation("androidx.lifecycle:lifecycle-viewmodel-compose:2.9.4")
    implementation("androidx.lifecycle:lifecycle-runtime-compose:2.9.4")
    implementation("org.jetbrains.kotlinx:kotlinx-coroutines-android:1.10.2")
    implementation("net.java.dev.jna:jna:5.18.1@aar")
    implementation("com.google.android.gms:play-services-code-scanner:16.1.0")
    testImplementation(kotlin("test-junit"))
}
