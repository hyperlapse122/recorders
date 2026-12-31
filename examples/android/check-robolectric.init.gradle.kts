// Verify that the native runtime resolves even when Maven Central rate-limits CI.
settingsEvaluated {
    dependencyResolutionManagement.repositories.withType<MavenArtifactRepository>().configureEach {
        if (url.host in setOf("repo.maven.apache.org", "repo1.maven.org")) {
            content { excludeModule("org.robolectric", "nativeruntime-dist-compat") }
        }
    }
}
