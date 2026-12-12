//! GraphQL query strings for `pr list`, `pr view`, `issue list`, `issue view` and `pr checks`.
//!
//! Lane D. The selections are copied from what real gh 2.102.0 sends (read from `GH_DEBUG=api` output and from
//! the gh source, `api/query_builder.go`, `pkg/cmd/pr/shared/lister.go`, `pkg/cmd/issue/list/http.go`,
//! `pkg/cmd/pr/shared/finder.go`, `pkg/cmd/issue/shared/lookup.go`). The query bodies and fragments are
//! derived from cli/cli, which is MIT licensed (Copyright (c) 2019 GitHub Inc.).
//!
//! `fields` are gh's own field names (the `--json` names). Every function takes the field list in the order gh
//! would have it, so the text of the query equals gh's (checked in `cmd/prissue_tests.rs` against recorded
//! queries, ignoring white space). Text mode has its own field lists below: the list ones are gh's, the view ones
//! are cut down to what the text output prints (the fragments themselves are gh's, only unused fields are left
//! out, which makes the response much smaller).

/// `pr list` fields gh asks for when printing text (`defaultFields` in `pkg/cmd/pr/list/list.go`).
pub const PR_LIST_TEXT_FIELDS: &[&str] =
    &["number", "title", "state", "url", "headRefName", "headRepositoryOwner", "isCrossRepository", "isDraft", "createdAt"];

/// `issue list` fields gh asks for when printing text (`defaultFields` plus `stateReason`).
pub const ISSUE_LIST_TEXT_FIELDS: &[&str] = &["number", "title", "url", "state", "updatedAt", "labels", "stateReason"];

/// What `pr view` text prints, in gh's order. gh also fetches mergeable, comments, reactions, commitsCount and the
/// check rollup, which only the terminal view uses.
pub const PR_VIEW_TEXT_FIELDS: &[&str] = &[
    "url", "number", "title", "state", "body", "author", "autoMergeRequest", "isDraft", "additions", "deletions",
    "reviewRequests", "reviews", "assignees", "labels", "milestone",
];

/// What `issue view` text prints, in gh's order (gh also fetches url, createdAt, reactions and stateReason).
pub const ISSUE_VIEW_TEXT_FIELDS: &[&str] = &[
    "number", "title", "state", "body", "author", "milestone", "assignees", "labels", "lastComment", "issueType",
    "parent", "subIssues", "subIssuesSummary", "blockedBy", "blocking",
];

/// `shortenQuery` of gh: drop the line feeds and tabs of a raw string literal, keep every space.
fn shorten(q: &str) -> String {
    q.chars().filter(|c| !matches!(c, '\n' | '\t')).collect()
}

/// The GraphQL selection of one field, as gh's `IssueGraphQL` writes it. An unknown name is its own selection
/// (a plain scalar), which is what gh does too.
pub fn fragment(field: &str) -> String {
    match field {
        "author" => "author{login,...on User{id,name}}",
        "mergedBy" => "mergedBy{login,...on User{id,name}}",
        "headRepositoryOwner" => "headRepositoryOwner{id,login,...on User{name}}",
        "headRepository" => "headRepository{id,name,nameWithOwner}",
        "assignees" => "assignees(first:100){nodes{id,login,name,databaseId},totalCount}",
        "labels" => "labels(first:100){nodes{id,name,description,color},totalCount}",
        "milestone" => "milestone{number,title,description,dueOn}",
        "autoMergeRequest" => {
            return shorten(
                "autoMergeRequest {authorEmail,commitBody,commitHeadline,mergeMethod,enabledAt,enabledBy{login,...on User{id,name}}}",
            )
        }
        "reviewRequests" => {
            return shorten(
                "reviewRequests(first: 100) {nodes {requestedReviewer {__typename,...on User{login,name},...on Bot{login},...on Team{organization{login}name,slug}}}}",
            )
        }
        "reviews" => {
            return shorten(
                "reviews(first: 100) {nodes {id,author{login},authorAssociation,submittedAt,body,state,commit{oid},reactionGroups{content,users{totalCount}}}pageInfo{hasNextPage,endCursor}totalCount}",
            )
        }
        "latestReviews" => "latestReviews(first: 100) {nodes {author{login},authorAssociation,submittedAt,body,state}}",
        "statusCheckRollup" => {
            return shorten(
                "statusCheckRollup: commits(last: 1) {nodes {commit {statusCheckRollup {contexts(first:100) {nodes {__typename...on StatusContext {context,state,targetUrl,createdAt,description},...on CheckRun {name,checkSuite{workflowRun{workflow{name}}},status,conclusion,startedAt,completedAt,detailsUrl}},pageInfo{hasNextPage,endCursor}}}}}}",
            )
        }
        "lastComment" => {
            return shorten(
                "comments(last: 1) {nodes {author{login,...on User{id,name}},authorAssociation,body,createdAt,includesCreatedEdit,isMinimized,minimizedReason,reactionGroups{content,users{totalCount}}},totalCount}",
            )
        }
        "issueType" => "issueType{id,name,description,color}",
        "parent" => "parent{id,number,title,url,state,repository{nameWithOwner}}",
        "subIssues" => "subIssues(first:100){nodes{id,number,title,url,state,repository{nameWithOwner}},totalCount}",
        "subIssuesSummary" => "subIssuesSummary{total,completed,percentCompleted}",
        "blockedBy" => "blockedBy(first:50){nodes{id,number,title,url,state,repository{nameWithOwner}},totalCount}",
        "blocking" => "blocking(first:50){nodes{id,number,title,url,state,repository{nameWithOwner}},totalCount}",
        other => return other.to_string(),
    }
    .to_string()
}

/// The selections of `fields` joined with `,` (gh's `IssueGraphQL`). Duplicates are dropped, first one wins, like
/// gh's string set.
pub fn selection(fields: &[&str]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for f in fields {
        if !seen.contains(f) {
            seen.push(f);
        }
    }
    seen.iter().map(|f| fragment(f)).collect::<Vec<_>>().join(",")
}

/// Fields as `&str`, for callers that hold `String`s.
fn strs(fields: &[String]) -> Vec<&str> {
    fields.iter().map(String::as_str).collect()
}

/// `pullRequests(...)` list query for these fields (gh `PullRequestList`). Variables: `owner`, `repo`, `limit`,
/// `state` (`["OPEN"]`), optional `endCursor`, `baseBranch`, `headBranch`. The result is at
/// `repository.pullRequests`.
pub fn pr_list(fields: &[String]) -> String {
    format!(
        "fragment pr on PullRequest{{{}}}{}",
        selection(&strs(fields)),
        r#"
		query PullRequestList(
			$owner: String!,
			$repo: String!,
			$limit: Int!,
			$endCursor: String,
			$baseBranch: String,
			$headBranch: String,
			$state: [PullRequestState!] = OPEN
		) {
			repository(owner: $owner, name: $repo) {
				pullRequests(
					states: $state,
					baseRefName: $baseBranch,
					headRefName: $headBranch,
					first: $limit,
					after: $endCursor,
					orderBy: {field: CREATED_AT, direction: DESC}
				) {
					totalCount
					nodes {
						...pr
					}
					pageInfo {
						hasNextPage
						endCursor
					}
				}
			}
		}"#
    )
}

/// Single-PR query (gh `PullRequestByNumber`). Variables: `owner`, `repo`, `pr_number`. The result is at
/// `repository.pullRequest`. gh always adds `id` and `number` to the fields.
pub fn pr_view(fields: &[String]) -> String {
    let mut all = strs(fields);
    for extra in ["id", "number"] {
        if !all.contains(&extra) {
            all.push(extra);
        }
    }
    pr_view_of(&all)
}

/// `pr_view` for a field list that is already complete (the text view's own list).
pub fn pr_view_of(fields: &[&str]) -> String {
    format!(
        r#"
	query PullRequestByNumber($owner: String!, $repo: String!, $pr_number: Int!) {{
		repository(owner: $owner, name: $repo) {{
			pullRequest(number: $pr_number) {{{}}}
		}}
	}}"#,
        selection(fields)
    )
}

/// The text view's `pr_view`: only what the output prints, with `reviews` and `autoMergeRequest` cut to the
/// fields that are read (author login and state; merge method and who enabled it).
pub fn pr_view_text() -> String {
    let fields: Vec<&str> = PR_VIEW_TEXT_FIELDS.iter().copied().chain(["id"]).collect();
    pr_view_of(&fields)
        .replace(&fragment("reviews"), "reviews(first: 100) {nodes {author{login},state},pageInfo{hasNextPage,endCursor}}")
        .replace(&fragment("autoMergeRequest"), "autoMergeRequest {mergeMethod,enabledBy{login}}")
}

/// A PR's project items (gh `PullRequestProjectItems`, a separate query that needs the `read:project` scope; gh
/// ignores its failure). Variables: `owner`, `name`, `number`, `endCursor` (null).
pub fn pr_project_items() -> String {
    r#"query PullRequestProjectItems($endCursor:String$name:String!$number:Int!$owner:String!){repository(owner: $owner, name: $name){pullRequest(number: $number){projectItems(first: 100, after: $endCursor){totalCount,nodes{id,project{id,title},status:fieldValueByName(name: "Status"){... on ProjectV2ItemFieldSingleSelectValue{optionId,name}}},pageInfo{hasNextPage,endCursor}}}}}"#
        .to_string()
}

/// An issue's project items (gh `IssueProjectItems`). Same variables as `pr_project_items`.
pub fn issue_project_items() -> String {
    r#"query IssueProjectItems($endCursor:String$name:String!$number:Int!$owner:String!){repository(owner: $owner, name: $name){issue(number: $number){projectItems(first: 100, after: $endCursor){totalCount,nodes{id,project{id,title},status:fieldValueByName(name: "Status"){... on ProjectV2ItemFieldSingleSelectValue{optionId,name}}},pageInfo{hasNextPage,endCursor}}}}}"#
        .to_string()
}

/// `issues(...)` list query (gh `IssueList`). Variables: `owner`, `repo`, `limit`, `states` (`["OPEN"]`),
/// optional `endCursor`. The result is at `repository.issues`; `repository.hasIssuesEnabled` says whether the
/// repository has issues.
pub fn issue_list(fields: &[String]) -> String {
    format!(
        "fragment issue on Issue {{{}}}{}",
        selection(&strs(fields)),
        r#"
	query IssueList($owner: String!, $repo: String!, $limit: Int, $endCursor: String, $states: [IssueState!] = OPEN, $assignee: String, $author: String, $mention: String) {
		repository(owner: $owner, name: $repo) {
			hasIssuesEnabled
			issues(first: $limit, after: $endCursor, orderBy: {field: CREATED_AT, direction: DESC}, states: $states, filterBy: {assignee: $assignee, createdBy: $author, mentioned: $mention}) {
				totalCount
				nodes {
					...issue
				}
				pageInfo {
					hasNextPage
					endCursor
				}
			}
		}
	}
	"#
    )
}

/// Fields gh's `PullRequestGraphQL` keeps: everything except the ones only issues have.
fn without_issue_only<'a>(fields: &[&'a str]) -> Vec<&'a str> {
    const ISSUE_ONLY: &[&str] = &[
        "isPinned", "stateReason", "closedByPullRequestsReferences", "issueType", "parent", "subIssues",
        "subIssuesSummary", "blockedBy", "blocking",
    ];
    fields.iter().copied().filter(|f| !ISSUE_ONLY.contains(f)).collect()
}

/// Single-issue query for `--json` (gh `IssueByNumber`): gh asks for the fields on both branches of
/// `issueOrPullRequest`. Variables: `owner`, `repo`, `number`. The result is at `repository.issue`; `__typename`
/// says which it is. gh adds `id`.
pub fn issue_view(fields: &[String]) -> String {
    let mut all = strs(fields);
    if !all.contains(&"id") {
        all.push("id");
    }
    let on_pr = without_issue_only(&all);
    issue_view_with(&selection(&all), Some(&selection(&on_pr)))
}

/// The text view's `issue_view`: only what the output prints, and no pull request branch (a PR is `__typename`
/// `PullRequest` with nothing else, which the command sends to gh). `lastComment` is cut to the comment count.
pub fn issue_view_text() -> String {
    let fields: Vec<&str> = ISSUE_VIEW_TEXT_FIELDS.iter().copied().chain(["id"]).collect();
    let on_issue = selection(&fields).replace(&fragment("lastComment"), "comments{totalCount}");
    issue_view_with(&on_issue, None)
}

fn issue_view_with(on_issue: &str, on_pr: Option<&str>) -> String {
    let pr_branch = on_pr.map(|s| format!("...on PullRequest{{{s}}}")).unwrap_or_default();
    format!(
        r#"
	query IssueByNumber($owner: String!, $repo: String!, $number: Int!) {{
		repository(owner: $owner, name: $repo) {{
			hasIssuesEnabled
			issue: issueOrPullRequest(number: $number) {{
				__typename
				...on Issue{{{on_issue}}}
				{pr_branch}
			}}
		}}
	}}"#
    )
}

/// A PR's head commit `statusCheckRollup.contexts`, by PR number, for `pr checks`: one call instead of gh's
/// four. Variables: `owner`, `repo`, `pr_number`. The result is at `repository.pullRequest`, with `number`,
/// `headRefName`, `id` and `statusCheckRollup.nodes[0].commit.statusCheckRollup.contexts{nodes,pageInfo}`.
/// The contexts selection is gh's `PullRequestStatusChecks` (the one `pr checks` uses, with the workflow run's
/// `event` for `--json event`); `isRequired` is only for `--required`, which is not served.
pub fn pr_checks() -> String {
    shorten(
        r#"
	query PullRequestChecks($owner: String!, $repo: String!, $pr_number: Int!) {
		repository(owner: $owner, name: $repo) {
			pullRequest(number: $pr_number) {
				number,
				headRefName,
				id,
				statusCheckRollup: commits(last: 1) {nodes {commit {statusCheckRollup {contexts(first:100) {nodes {__typename...on StatusContext {context,state,targetUrl,createdAt,description},...on CheckRun {name,checkSuite{workflowRun{event,workflow{name}}},status,conclusion,startedAt,completedAt,detailsUrl}},pageInfo{hasNextPage,endCursor}}}}}}
			}
		}
	}"#,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(q: &str) -> String {
        q.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn v(fields: &[&str]) -> Vec<String> {
        fields.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn list_queries_carry_the_fields_in_the_given_order() {
        let q = pr_list(&v(&["number", "author", "labels"]));
        assert!(q.starts_with("fragment pr on PullRequest{number,author{login,...on User{id,name}},labels(first:100){nodes{id,name,description,color},totalCount}}"));
        assert!(q.contains("query PullRequestList("));
        let q = issue_list(&v(&["number", "stateReason"]));
        assert!(q.starts_with("fragment issue on Issue {number,stateReason}"));
        assert!(q.contains("hasIssuesEnabled"));
    }

    #[test]
    fn duplicate_fields_are_selected_once() {
        assert_eq!(selection(&["number", "title", "number"]), "number,title");
    }

    #[test]
    fn view_queries_add_id_and_number_like_gh() {
        let q = pr_view(&v(&["title"]));
        assert!(q.contains("pullRequest(number: $pr_number) {title,id,number}"));
        let q = pr_view(&v(&["number", "title"]));
        assert!(q.contains("{number,title,id}"));
        let q = issue_view(&v(&["title", "stateReason"]));
        // the pull request branch drops the issue-only fields
        assert!(norm(&q).contains("...onIssue{title,stateReason,id}"));
        assert!(norm(&q).contains("...onPullRequest{title,id}"));
    }

    #[test]
    fn text_views_ask_for_less_than_gh() {
        let q = pr_view_text();
        assert!(!q.contains("statusCheckRollup") && !q.contains("comments") && !q.contains("reactionGroups"));
        assert!(q.contains("reviews(first: 100) {nodes {author{login},state}"));
        assert!(q.contains("autoMergeRequest {mergeMethod,enabledBy{login}}"));
        let q = issue_view_text();
        assert!(q.contains("comments{totalCount}") && !q.contains("on PullRequest") && q.contains("__typename"));
        assert!(q.contains("blockedBy(first:50)"));
    }

    #[test]
    fn project_item_queries_and_checks_query_are_single_line_graphql() {
        assert!(pr_project_items().contains("pullRequest(number: $number){projectItems"));
        assert!(issue_project_items().contains("issue(number: $number){projectItems"));
        let q = pr_checks();
        assert!(!q.contains('\n') && !q.contains('\t'));
        assert!(q.contains("$pr_number: Int!") && q.contains("contexts(first:100)") && q.contains("event,workflow{name}"));
    }
}
