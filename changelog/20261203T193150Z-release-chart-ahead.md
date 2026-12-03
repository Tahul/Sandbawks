# Release script: a patch release skips past a chart that ran ahead

A feature PR that edits the Helm chart must bump `Chart.yaml`'s `version`, because the chart-version-bump CI check requires it. That leaves the chart one patch ahead of the code. #91 did exactly this, bumping the chart to 0.1.32 while the code was at 0.1.31. `just release-patch` then refused to run: "Chart.yaml version 0.1.32 is not below 0.1.32".

`scripts/release.sh prepare patch` now releases the chart's next patch version instead, so code and chart land on one version again. With the code at 0.1.31 and the chart at 0.1.32, it releases 0.1.33. It logs that it skipped. The version is passed to `cargo release version` explicitly instead of as a level. A chart ahead by a minor or major version is still refused, as before.

`scripts/test-release.sh` covers the skip: the branch name, the workspace and `Cargo.lock` versions, and the chart's `version` and `appVersion`. Its `cargo` stub accepts an explicit version.
