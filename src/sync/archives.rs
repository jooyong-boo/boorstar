use super::{ArchiveChoice, Github, git::Marker};
use crate::{harness::run, installer::validate_source};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;

const QUERY: &str = r#"query($endCursor:String) {
  viewer {
    repositories(first:50, after:$endCursor, privacy:PRIVATE,
                 affiliations:[OWNER,COLLABORATOR,ORGANIZATION_MEMBER],
                 orderBy:{field:NAME,direction:ASC}) {
      nodes {
        id nameWithOwner visibility
        marker:object(expression:"refs/heads/archive-format:format.json") {
          __typename
          ... on Blob { byteSize isBinary text }
        }
      }
      pageInfo { hasNextPage endCursor }
    }
  }
}"#;

pub fn discover_archives() -> Result<Vec<ArchiveChoice>> {
    let mut cmd = Github::gh();
    cmd.args([
        "api",
        "graphql",
        "--hostname",
        "github.com",
        "--paginate",
        "--slurp",
        "-f",
        &format!("query={QUERY}"),
    ]);
    let (code, text) = run(cmd, None, 60)
        .context("GitHub 보관소를 조회할 수 없습니다. gh 설치와 로그인을 확인하세요.")?;
    ensure!(
        code == 0,
        "GitHub 보관소 목록을 조회하지 못했습니다. gh 로그인과 네트워크를 확인하세요."
    );
    archive_choices(&text)
}
#[derive(Deserialize)]
struct Page {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<serde::de::IgnoredAny>,
}
#[derive(Deserialize)]
struct Data {
    viewer: Viewer,
}
#[derive(Deserialize)]
struct Viewer {
    repositories: Repos,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repos {
    nodes: Vec<Option<Node>>,
    page_info: PageInfo,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    id: String,
    name_with_owner: String,
    visibility: String,
    marker: Option<Blob>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Blob {
    #[serde(rename = "__typename")]
    kind: String,
    byte_size: Option<usize>,
    is_binary: Option<bool>,
    text: Option<String>,
}
impl Node {
    fn choice(self) -> Option<ArchiveChoice> {
        if self.visibility != "PRIVATE"
            || self.id.is_empty()
            || validate_source(&self.name_with_owner).is_err()
        {
            return None;
        }
        let blob = self.marker?;
        let text = blob.text?;
        if blob.kind != "Blob"
            || blob.is_binary != Some(false)
            || text.len() > 4096
            || blob.byte_size != Some(text.len())
        {
            return None;
        }
        let marker = Marker::parse(&text).ok()?;
        Some(ArchiveChoice {
            slug: self.name_with_owner,
            repo_id: self.id,
            archive: marker.archive,
        })
    }
}
pub(super) fn archive_choices(text: &str) -> Result<Vec<ArchiveChoice>> {
    let pages: Vec<Page> =
        serde_json::from_str(text).context("GitHub 보관소 목록 형식이 올바르지 않습니다")?;
    let count = pages.len();
    ensure!(count > 0, "GitHub가 목록 조회 결과를 반환하지 않았습니다");
    let mut found = BTreeMap::new();
    for (index, page) in pages.into_iter().enumerate() {
        ensure!(
            page.errors.is_empty(),
            "GitHub가 보관소 목록 일부를 반환하지 못했습니다"
        );
        let repos = page
            .data
            .context("GitHub 보관소 목록이 누락됐습니다")?
            .viewer
            .repositories;
        ensure!(
            repos.page_info.has_next_page == (index + 1 < count),
            "GitHub 보관소 목록을 끝까지 읽지 못했습니다"
        );
        for choice in repos.nodes.into_iter().flatten().filter_map(Node::choice) {
            if let Some(old) = found.insert(choice.slug.clone(), choice.clone()) {
                ensure!(
                    old == choice,
                    "조회하는 동안 보관소가 변경됐습니다. 목록을 새로고침하세요"
                );
            }
        }
    }
    Ok(found.into_values().collect())
}
