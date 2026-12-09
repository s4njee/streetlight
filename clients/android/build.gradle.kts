buildscript {
    // AGP provides built-in Kotlin. Use the same Kotlin compiler version as
    // the Compose compiler plugin instead of applying a second Android plugin.
    repositories {
        google()
        mavenCentral()
    }
    dependencies {
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.3.20")
    }
}

plugins {
    id("com.android.application") version "9.3.1" apply false
    id("org.jetbrains.kotlin.plugin.compose") version "2.3.20" apply false
}
