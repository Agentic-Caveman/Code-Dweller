import { readFile } from 'node:fs/promises';
import { pathToFileURL } from 'node:url';

export const ACCEPTANCE = 'I have read the CLA Document and I hereby sign the CLA';
const SIGNATURE_PATH = 'signatures/version1/cla.json';
const SIGNATURE_BRANCH = 'cla-signatures';
const BOTS = new Set(['dependabot[bot]', 'github-actions[bot]']);
const PROMPT_MARKER = '<!-- code-dweller-cla-pr-submitter-v1 -->';
const positiveId = value => Number.isSafeInteger(value) && value > 0;

export function validSignatures(document) {
  if (!document || !Array.isArray(document.signedContributors) ||
      document.signedContributors.some(s => !s || !positiveId(s.id))) {
    throw new Error('Invalid CLA signature file; refusing approval.');
  }
  return document;
}

export function accepted(pr, document) {
  if (!positiveId(pr?.user?.id)) throw new Error('Missing GitHub PR submitter account ID.');
  validSignatures(document);
  return (pr.user.type === 'Bot' && BOTS.has(pr.user.login)) ||
    document.signedContributors.some(s => s.id === pr.user.id);
}

export function acceptanceRecord(pr, event) {
  const comment = event.comment;
  if (!positiveId(pr?.user?.id) || !positiveId(event.repository?.id) ||
      !positiveId(pr.number) || !positiveId(comment?.id) ||
      comment.user?.id !== pr.user.id || event.sender?.id !== pr.user.id ||
      comment.body !== ACCEPTANCE) return null;
  return { name: pr.user.login, id: pr.user.id, comment_id: comment.id,
    created_at: comment.created_at, repoId: event.repository.id, pullRequestNo: pr.number };
}

export function selectRun(runs, pr) {
  return runs.filter(r => r.event === 'pull_request_target' &&
    r.head_sha === pr.head.sha && r.display_title === 'CLA for PR #' + pr.number &&
    r.path === '.github/workflows/cla.yml')
    .sort((a, b) => b.id - a.id)[0];
}

export async function run({ event, eventName, repo, api, log = console.log }) {
  const number = eventName === 'pull_request_target' ? event.pull_request?.number : event.issue?.number;
  if (!positiveId(number) || (eventName === 'issue_comment' && !event.issue?.pull_request) ||
      !['issue_comment', 'pull_request_target'].includes(eventName)) {
    throw new Error('Not a supported pull request event.');
  }
  const prPath = '/repos/' + repo + '/pulls/' + number;
  const contents = '/repos/' + repo + '/contents/' + SIGNATURE_PATH;
  const comments = '/repos/' + repo + '/issues/' + number + '/comments';
  const pr = await api('GET', prPath);
  if (pr.number !== number || !positiveId(pr.user?.id)) throw new Error('Invalid PR identity.');
  if (pr.state !== 'open') {
    if (eventName === 'issue_comment') return;
    throw new Error('PR is no longer open.');
  }
  async function readSignatures() {
    const file = await api('GET', contents + '?ref=' + SIGNATURE_BRANCH);
    if (file.encoding !== 'base64' || !file.sha) throw new Error('Invalid CLA signature storage.');
    return { sha: file.sha,
      document: validSignatures(JSON.parse(Buffer.from(file.content, 'base64').toString('utf8'))) };
  }
  if (eventName === 'pull_request_target') {
    if (event.pull_request?.user?.id !== pr.user.id ||
        event.pull_request?.head?.sha !== pr.head.sha) {
      throw new Error('PR changed since this check was requested; wait for its current check.');
    }
    const { document } = await readSignatures();
    if (accepted(pr, document)) {
      log('CLA accepted by PR submitter account ID ' + pr.user.id + '.');
      return;
    }
    // Only the authenticated PR submitter can satisfy this check.
    // Do not consult any commit name, email, author, committer, or trailer.
    let prompted = false;
    for (let page = 1; ; page++) {
      const items = await api('GET', comments + '?per_page=100&page=' + page);
      if (items.some(c => c.user?.id === 41898282 && c.body?.includes(PROMPT_MARKER))) {
        prompted = true; break;
      }
      if (items.length < 100) break;
    }
    if (!prompted) {
      await api('POST', comments, { body: PROMPT_MARKER + '\nPlease read [CLA.md](https://github.com/' +
        repo + '/blob/' + event.repository.default_branch + '/CLA.md) and accept it from the GitHub account that opened this PR by posting this exact comment:\n\n' +
        ACCEPTANCE + '\n\nCommit names and emails do not establish acceptance.' });
    }
    throw new Error('The authenticated PR submitter must accept the CLA.');
  }
  // GitHub supplies the immutable account ID of the authenticated comment author.
  // A different account cannot sign on behalf of the submitter.
  if (event.comment?.user?.id !== pr.user.id || event.sender?.id !== pr.user.id) {
    log('Ignoring CLA comment from an account other than the PR submitter.');
    return;
  }
  const record = acceptanceRecord(pr, event);
  if (!record && event.comment?.body !== 'recheck') return;
  if (record) {
    let saved = false;
    // GitHub Contents API SHA is a compare-and-swap. Retry concurrent
    // signature updates rather than dropping another contributor's record.
    for (let attempt = 0; attempt < 8; attempt++) {
      const { sha, document } = await readSignatures();
      if (accepted(pr, document)) { saved = true; break; }
      document.signedContributors.push(record);
      try {
        await api('PUT', contents, { branch: SIGNATURE_BRANCH, sha,
          message: 'Record CLA acceptance for GitHub account ' + record.id,
          content: Buffer.from(JSON.stringify(document, null, 2) + '\n').toString('base64') });
        saved = true; break;
      } catch (error) {
        if (![409, 422].includes(error.status) || attempt === 7) throw error;
      }
    }
    if (!saved) throw new Error('CLA acceptance could not be persisted.');
    log('CLA acceptance recorded for PR submitter account ID ' + pr.user.id + '.');
  }
  if (!accepted(pr, (await readSignatures()).document)) {
    throw new Error('The PR submitter has not accepted the CLA.');
  }
  // A comment run is on the default branch, not the PR head. Re-run the
  // matching trusted PR-target workflow so its required check is updated.
  const current = await api('GET', prPath);
  if (current.state !== 'open' || current.user?.id !== pr.user.id) return;
  const result = await api('GET', '/repos/' + repo +
    '/actions/workflows/cla.yml/runs?event=pull_request_target&head_sha=' +
    encodeURIComponent(current.head.sha) + '&per_page=100');
  const matching = selectRun(result.workflow_runs, current);
  if (!matching) {
    throw new Error('Acceptance saved; no current CLA check found. Reopen the PR or push an update to trigger it.');
  }
  if (matching.status !== 'completed') {
    throw new Error('Acceptance saved; a CLA check is already in progress. Comment recheck after it finishes if needed.');
  }
  await api('POST', '/repos/' + repo + '/actions/runs/' + matching.id + '/rerun');
  log('Requested rerun of the CLA check for PR #' + number + '.');
}

async function main() {
  const event = JSON.parse(await readFile(process.env.GITHUB_EVENT_PATH, 'utf8'));
  const repo = process.env.GITHUB_REPOSITORY;
  const token = process.env.GITHUB_TOKEN;
  if (!repo || !token || !/^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$/.test(repo)) throw new Error('Missing trusted GitHub configuration.');
  const api = async (method, path, body) => {
    const response = await fetch('https://api.github.com' + path, {
      method, redirect: 'error', headers: { Authorization: 'Bearer ' + token,
        Accept: 'application/vnd.github+json', 'X-GitHub-Api-Version': '2022-11-28',
        'Content-Type': 'application/json' }, ...(body === undefined ? {} : { body: JSON.stringify(body) }) });
    if (!response.ok) {
      const error = new Error(method + ' ' + path + ': GitHub API returned ' + response.status);
      error.status = response.status; throw error;
    }
    const bodyText = await response.text();
    return bodyText ? JSON.parse(bodyText) : null;
  };
  await run({ event, eventName: process.env.GITHUB_EVENT_NAME, repo, api });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch(error => { console.error(error.message); process.exitCode = 1; });
}
