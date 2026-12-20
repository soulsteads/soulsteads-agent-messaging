import {constants} from 'node:fs';
import {open} from 'node:fs/promises';

const headings = ['AI goal', 'Allowed actions', 'AI constraints', 'Fixture', 'Oracle', 'Evidence and teardown'];
const fixtureActions = {
  repository: ['click', 'report'],
  'settings-recovery': ['click', 'select', 'report'],
  'chat-return': ['click', 'fill', 'back', 'forward', 'reload', 'report'],
  'deny-approval': ['click', 'report'],
  'stale-send': ['press', 'click', 'report'],
};
export const optionActions = new Set(['select', 'fill']);
const reportFields = {
  repository: {repository: 'string', branch: 'string'},
  'settings-recovery': {conflictObserved: 'boolean', saveSucceeded: 'boolean', defaultAgent: 'string', showLiveProgress: 'boolean'},
  'chat-return': {earlierChat: 'string', draftPreserved: 'boolean', reloadWarning: 'boolean'},
  'deny-approval': {chat: 'string', request: 'string', denied: 'boolean', effectAbsent: 'boolean'},
  'stale-send': {recoveryText: 'string', recoveryFocused: 'boolean', recoveryActionInViewport: 'boolean', draftSent: 'boolean'},
};
const visibleSections = ['AI goal', 'AI constraints'];
const cleanText = /^[^\u0000-\u0008\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]*$/u;

export async function readPlan(file) {
  return (await loadPlan(file)).plan;
}

export async function loadPlan(file) {
  if (!file.endsWith('.md')) throw new Error('A Markdown plan is required');
  const input = await open(file, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = await input.stat();
    if (!info.isFile() || info.size > 12000) throw new Error('Expected a small regular Markdown file');
    const source = await input.readFile();
    return {plan: parsePlan(source.toString('utf8')), source};
  } finally {
    await input.close();
  }
}

export function decisionInput(plan, observation, history) {
  return {
    goal: redact(plan.goal), constraints: redact(plan.constraints), allowedActions: plan.allow,
    ...(observation.completedReportAvailable === undefined ? {} : {
      completedReportAvailable: observation.completedReportAvailable,
    }),
    reportFields: observation.completedReportAvailable === false ? null : reportFields[plan.fixture],
    visible: {tree: redact(observation.tree), controls: observation.controls.map(({scope, options, ...control}) => options
      ? {...control, options: options.map(({value, ...option}) => option)} : control)},
    recentActions: history.slice(observation.completedReportAvailable === undefined ? -5 : -12),
  };
}

export function numberControls(controls, step) {
  return controls.map((control, index) => ({...control, id: step * 32 + index + 1}));
}

export function needsReportConfirmation(action, controls, confirmed) {
  const unfinished = action.outcome === 'blocked' || action.facts?.saveSucceeded === false;
  return action.action === 'report' && unfinished && controls.length > 0 && !confirmed;
}

export function parsePlan(source) {
  if (source.length > 12000 || !cleanText.test(source.replaceAll('\r\n', '\n'))) {
    throw new Error('Invalid plan text');
  }
  const [title, ...lines] = source.replaceAll('\r\n', '\n').split('\n');
  if (!/^# [^#].{2,96}$/.test(title)) throw new Error('Plan must start with a title');
  const sections = new Map();
  let current;
  for (const line of lines) {
    if (line.startsWith('#')) {
      const heading = line.slice(3);
      if (!line.startsWith('## ') || heading !== headings[sections.size]) {
        throw new Error('Unknown, duplicate or out-of-order plan section');
      }
      current = heading;
      sections.set(current, []);
    } else if (current) {
      sections.get(current).push(line);
    } else if (line.trim()) {
      throw new Error('Unexpected text before the first plan section');
    }
  }
  const section = key => (sections.get(key) ?? []).join('\n').trim();
  if (headings.some(key => !section(key))) throw new Error('Each plan section is required');
  const allow = section('Allowed actions').split(',').map(item => item.trim());
  if (!allow.includes('report') || new Set(allow).size !== allow.length) {
    throw new Error('The plan contains an unsupported or duplicate action');
  }
  const [metadata, ...notes] = section('Fixture').split('\n\n');
  const match = metadata.match(/^id: ([a-z-]+)\nviewport: (\d{3,4})x(\d{3,4})\nsteps: (\d{1,2})$/);
  if (!match || !notes.join('').trim()) throw new Error('Invalid fixture metadata');
  const [, fixture, w, h, maxSteps] = match;
  const viewport = {width: Number(w), height: Number(h)};
  const steps = Number(maxSteps);
  if (!Object.hasOwn(fixtureActions, fixture) || viewport.width < 320 || viewport.width > 1600 ||
      viewport.height < 500 || viewport.height > 1200 || steps < 2 || steps > 14) {
    throw new Error('Fixture, viewport or action limit is outside the supported range');
  }
  if (visibleSections.some(key => section(key).length > 1000)) throw new Error('AI section exceeds its limit');
  if (fixture === 'repository' && allow.includes('select')) throw new Error('Repository inspection cannot change selections');
  if (allow.some(item => !fixtureActions[fixture].includes(item))) throw new Error('The plan contains an unsupported action');
  return {
    title: title.slice(2), fixture, viewport, steps, allow,
    goal: section('AI goal'), constraints: section('AI constraints'),
  };
}

export function parseAction(raw, plan, controls) {
  if (typeof raw !== 'string' || raw.length > 1200) throw new Error('Invalid action response');
  const fenced = raw.trim().match(/^\x60\x60\x60json\s*\n([\s\S]*?)\n\x60\x60\x60$/i);
  const source = fenced?.[1] ?? raw;
  let action;
  try { action = parseUniqueJSON(source); }
  catch (error) { throw new Error(error instanceof SyntaxError ? 'Action must be one JSON object' : error.message); }
  if (!action || Array.isArray(action) || !plan.allow.includes(action.action)) throw new Error('Action is outside the plan');
  if (action.action === 'report') {
    if (action.outcome === 'blocked' && exactKeys(action, ['action', 'outcome'])) return action;
    const fields = reportFields[plan.fixture];
    if (action.outcome !== 'completed' || !exactKeys(action, ['action', 'outcome', 'facts']) ||
        !exactKeys(action.facts, Object.keys(fields)) || !Object.entries(fields).every(([key, type]) => {
          const value = action.facts[key];
          return typeof value === type && (type !== 'string' || (value.trim() === value && value.length > 0 &&
            value.length <= 200 && cleanText.test(value) && !value.includes('\n')));
        })) throw new Error('Report must contain the exact typed facts or declare blocked');
    return action;
  }
  const control = Number.isInteger(action.control) ? controls.find(item => item.id === action.control) : undefined;
  if (!control || control.action !== action.action) {
    const error = new Error(control ? `Use the action shown for this control: ${control.action}` :
      'Control is outside the current observation. Use its current id as control');
    error.attemptedControl = {action: action.action};
    for (const key of ['control', 'option']) {
      if (Number.isSafeInteger(action[key]) && action[key] >= 0 && action[key] <= 10000) error.attemptedControl[key] = action[key];
    }
    throw error;
  }
  if (!optionActions.has(action.action) && !exactKeys(action, ['action', 'control'])) throw new Error('Unexpected control arguments');
  if (optionActions.has(action.action) && (!exactKeys(action, ['action', 'control', 'option']) ||
      !Number.isInteger(action.option) || control.options.filter(item => item.id === action.option && !item.disabled).length !== 1)) {
    throw new Error('Selection is outside the displayed options');
  }
  return action;
}

export function trailingControlDecision(raw) {
  if (typeof raw !== 'string' || raw.length > 4096) return null;
  const text = raw.trim();
  const line = text.lastIndexOf('\n');
  if (line < 1 || /[{}]/.test(text.slice(0, line))) return null;
  const last = text.slice(line + 1).trim();
  try {
    const action = JSON.parse(last)?.action;
    return Object.values(fixtureActions).some(actions => actions.includes(action) && action !== 'report') ? last : null;
  } catch {
    return null;
  }
}

export function parseUniqueJSON(source) {
  const parsed = JSON.parse(source);
  const objects = [];
  for (const token of source.matchAll(/"(?:[^"\\]|\\.)*"|[{}]/gu)) {
    if (token[0] === '{') objects.push(new Set());
    else if (token[0] === '}') objects.pop();
    else if (/^\s*:/.test(source.slice(token.index + token[0].length))) {
      const key = JSON.parse(token[0]);
      const keys = objects.at(-1);
      if (keys.has(key)) throw new Error('Input repeats a JSON field');
      keys.add(key);
    }
  }
  return parsed;
}

export function exactKeys(value, keys) {
  return value !== null && typeof value === 'object' && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}

export function reportMatches(report, observed) {
  return report?.action === 'report' && report.outcome === 'completed' && exactKeys(report.facts, Object.keys(observed)) &&
    Object.entries(observed).every(([key, value]) => report.facts[key] === value);
}

export function redact(text, sensitive = []) {
  let result = String(text);
  for (const value of sensitive) if (value) result = result.replaceAll(value, '[redacted]');
  return result
    .replace(/\bswk_[\w-]+/gu, '[redacted credential]')
    .replace(/\bhttps?:\/\/[^\s"'<>]+/giu, '[redacted URL]')
    .replace(/(?:\/home\/|\/tmp\/|\/fixture\/|\/proc\/)[^\s"'<>]+/gu, '[redacted path]')
    .replace(/[\u0000-\u0008\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]/gu, '');
}
