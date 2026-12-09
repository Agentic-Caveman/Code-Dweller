import test from 'node:test';
import assert from 'node:assert/strict';
import { ACCEPTANCE, accepted, acceptanceRecord, selectRun, run } from './cla-pr-submitter.mjs';

const owner = { id: 20, login: 'actual-opener', type: 'User' };
const other = { id: 10, login: 'signed-historical-author', type: 'User' };
const repo = 'example/project';
const prPath = '/repos/' + repo + '/pulls/3';
const contents = '/repos/' + repo + '/contents/signatures/version1/cla.json';
const pr = { number: 3, state: 'open', user: owner, head: { sha: 'current-head' },
  author: other, committer: other, commits: [{ author: other, email: 'historical@example.invalid' }] };
const signature = id => ({ id, name: 'record', comment_id: 1000, repoId: 1, pullRequestNo: 2 });
const document = (...ids) => ({ signedContributors: ids.map(signature) });
const repository = { id: 1, default_branch: 'main' };
const pullEvent = { repository, pull_request: pr };
const commentEvent = (who = owner, body = ACCEPTANCE) => ({
  repository, issue: { number: 3, pull_request: {} }, sender: who,
  comment: { id: 100, user: who, body, created_at: '2026-12-09T00:00:00Z' }
});
const workflowRun = { id: 8, event: 'pull_request_target', head_sha: pr.head.sha,
  display_title: 'CLA for PR #3', status: 'completed', path: '.github/workflows/cla.yml' };

function fixture({ ids = [], currentPr = pr, runs = [workflowRun], failWriteOnce = false, failRead = false } = {}) {
  let stored = document(...ids);
  const calls = [];
  const api = async (method, path, body) => {
    calls.push({ method, path, body });
    if (method === 'GET' && path === prPath) return currentPr;
    if (method === 'GET' && path === contents + '?ref=cla-signatures') {
      if (failRead) throw new Error('API unavailable');
      return { sha: 'file-sha', encoding: 'base64', content: Buffer.from(JSON.stringify(stored)).toString('base64') };
    }
    if (method === 'PUT' && path === contents) {
      assert.equal(body.sha, 'file-sha');
      assert.equal(body.branch, 'cla-signatures');
      if (failWriteOnce) {
        failWriteOnce = false;
        stored.signedContributors.push(signature(30));
        throw Object.assign(new Error('conflict'), { status: 409 });
      }
      stored = JSON.parse(Buffer.from(body.content, 'base64').toString());
      return {};
    }
    if (method === 'GET' && path.includes('/issues/3/comments?')) return [];
    if (method === 'POST' && path.endsWith('/issues/3/comments')) return {};
    if (method === 'GET' && path.includes('/actions/workflows/cla.yml/runs?')) return { workflow_runs: runs };
    if (method === 'POST' && path === '/repos/' + repo + '/actions/runs/8/rerun') return null;
    throw new Error('Unexpected request: ' + method + ' ' + path);
  };
  return { calls, stored: () => stored, execute: (event, eventName) =>
    run({ event, eventName, repo, api, log: () => {} }) };
}
test('signed historical commit author does not satisfy unsigned PR opener', async () => {
  const f = fixture({ ids: [other.id] });
  assert.equal(accepted(pr, document(other.id)), false);
  await assert.rejects(f.execute(pullEvent, 'pull_request_target'), /submitter must accept/);
  assert.ok(f.calls.some(c => c.method === 'POST' && c.path.endsWith('/comments')));
  assert.ok(f.calls.every(c => !c.path.includes('/commits')));
});
test('signed PR opener passes regardless of unknown or differing commit identities', async () => {
  const f = fixture({ ids: [owner.id] });
  await f.execute(pullEvent, 'pull_request_target');
  assert.ok(f.calls.every(c => c.method === 'GET' && !c.path.includes('/commits')));
});
test('account ID, not matching login or commit email, determines acceptance', () => {
  assert.equal(accepted({ ...pr, user: { ...owner, login: other.login } }, document(other.id)), false);
  assert.equal(accepted({ ...pr, user: { ...owner, login: 'renamed' } }, document(owner.id)), true);
  assert.throws(() => accepted({ ...pr, user: { login: owner.login } }, document(owner.id)), /Missing/);
});
test('existing bot exemptions require an actual bot account', () => {
  assert.equal(accepted({ user: { id: 44, login: 'dependabot[bot]', type: 'Bot' } }, document()), true);
  assert.equal(accepted({ user: { id: 44, login: 'dependabot[bot]', type: 'User' } }, document()), false);
  assert.equal(accepted({ user: { id: 44, login: 'unlisted[bot]', type: 'Bot' } }, document()), false);
});
test('malformed signature data fails closed', () => {
  assert.throws(() => accepted(pr, { signedContributors: [{ id: '' }] }), /Invalid CLA/);
  assert.throws(() => accepted(pr, {}), /Invalid CLA/);
});
test('exact acceptance is attributed only to authenticated PR opener', () => {
  assert.equal(acceptanceRecord(pr, commentEvent(other)), null);
  assert.equal(acceptanceRecord(pr, { ...commentEvent(), sender: other }), null);
  assert.equal(acceptanceRecord(pr, commentEvent(owner, ACCEPTANCE + ' ')), null);
  assert.deepEqual(acceptanceRecord(pr, commentEvent()), {
    name: owner.login, id: owner.id, comment_id: 100, created_at: '2026-12-09T00:00:00Z', repoId: 1, pullRequestNo: 3 });
});
test('another account cannot record consent or trigger approval', async () => {
  const f = fixture({ ids: [other.id] });
  await f.execute(commentEvent(other), 'issue_comment');
  assert.equal(f.calls.length, 1);
  assert.deepEqual(f.stored(), document(other.id));
});
test('acceptance preserves existing signatures, retries conflicts, reruns exact PR check', async () => {
  const f = fixture({ ids: [other.id], failWriteOnce: true, runs: [
    { ...workflowRun, id: 99, display_title: 'CLA for PR #4' },
    { ...workflowRun, id: 100, head_sha: 'old-head' }, workflowRun ] });
  await f.execute(commentEvent(), 'issue_comment');
  assert.deepEqual(f.stored().signedContributors.map(s => s.id), [other.id, 30, owner.id]);
  assert.equal(f.calls.filter(c => c.method === 'PUT').length, 2);
  assert.equal(f.calls.at(-1).path, '/repos/' + repo + '/actions/runs/8/rerun');
  await f.execute(pullEvent, 'pull_request_target');
});
test('returning contributor can recheck without duplicating signature', async () => {
  const f = fixture({ ids: [owner.id] });
  await f.execute(commentEvent(), 'issue_comment');
  await f.execute(commentEvent(owner, 'recheck'), 'issue_comment');
  assert.ok(f.calls.every(c => c.method !== 'PUT'));
});
test('recheck alone cannot grant acceptance', async () => {
  const f = fixture({ ids: [other.id] });
  await assert.rejects(f.execute(commentEvent(owner, 'recheck'), 'issue_comment'), /has not accepted/);
  assert.ok(f.calls.every(c => c.method === 'GET'));
});
test('stale PR event and failed signature lookup fail closed', async () => {
  await assert.rejects(fixture({ ids: [owner.id], currentPr: { ...pr, head: { sha: 'new' } } })
    .execute(pullEvent, 'pull_request_target'), /PR changed/);
  await assert.rejects(fixture({ ids: [owner.id], failRead: true }).execute(pullEvent, 'pull_request_target'), /API unavailable/);
});
test('missing current workflow does not rerun another PR or discard consent', async () => {
  const f = fixture({ runs: [{ ...workflowRun, display_title: 'CLA for PR #4' }] });
  await assert.rejects(f.execute(commentEvent(), 'issue_comment'), /Acceptance saved; no current/);
  assert.equal(f.stored().signedContributors[0].id, owner.id);
  assert.ok(f.calls.every(c => !c.path.endsWith('/rerun')));
});
test('rerun selector binds current PR number, SHA, event and workflow path', () => {
  assert.equal(selectRun([ { ...workflowRun, id: 100, path: 'other.yml' },
    { ...workflowRun, id: 101, event: 'issue_comment' }, workflowRun ], pr), workflowRun);
});
