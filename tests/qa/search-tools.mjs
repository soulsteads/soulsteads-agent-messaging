import {exactKeys, optionActions, parseUniqueJSON} from './plan.mjs';

const browserHelp = {
  back: 'Navigate to the previous entry in this tab’s browser history.',
  forward: 'Navigate to the next entry in this tab’s browser history.',
  reload: 'Reload the active tab. The tester dismisses any browser warning before proceeding.',
  press: 'Activate this button with Enter.',
};

// The model selects one registered operation. Tool names include the current
// control number so a tool issued for a prior observation cannot act again.
export function searchTools(payload) {
  const definitions = [];
  const handlers = new Map();
  const add = (name, description, properties, decode) => {
    definitions.push({type: 'function', function: {name, description, parameters: {
      type: 'object', properties, required: Object.keys(properties), additionalProperties: false,
    }}});
    handlers.set(name, {decode, fields: Object.keys(properties)});
  };

  for (const {action, id, label, options, expanded, title, role} of payload.visible.controls) {
    const slug = label.toLowerCase().replace(/[^a-z0-9]+/g, '_').replace(/^_+|_+$/g, '').slice(0, 32);
    const name = `${action}_${slug}_${id}`;
    const description = [label, role, title, expanded === undefined ? '' : expanded ? 'expanded' : 'collapsed', browserHelp[action]]
      .filter(Boolean).join('. ');
    const choice = optionActions.has(action);
    const visibleOptions = choice ? options.filter(option => !option.disabled) : [];
    if (choice && (!visibleOptions.length || new Set(visibleOptions.map(option => option.label)).size !== visibleOptions.length)) continue;
    add(name, description, choice ? {text: {type: 'string', enum: visibleOptions.map(option => option.label)}} : {},
      args => {
        if (!choice) return {action, control: id};
        const selected = visibleOptions.find(option => option.label === args.text);
        if (selected) return {action, control: id, option: selected.id};
      });
  }

  add('report_blocked', 'Report that you cannot complete the user goal from the available observations.', {},
    () => ({action: 'report', outcome: 'blocked'}));
  if (payload.reportFields) {
    const properties = Object.fromEntries(Object.entries(payload.reportFields).map(([field, type]) => [field, {type}]));
    add('report_completed', 'Report the observed outcome using the named facts.', properties,
      facts => ({action: 'report', outcome: 'completed', facts}));
  }

  function decision(toolCalls) {
    if (!Array.isArray(toolCalls) || toolCalls.length !== 1) return {rejected: 'expected_one_tool_call'};
    const call = toolCalls[0];
    const func = call?.type === 'function' && call.function;
    const handler = func && handlers.get(func.name);
    if (!handler) return {rejected: 'tool_outside_current_observation'};
    if (typeof call.id !== 'string' || !/^[A-Za-z0-9_-]{1,120}$/.test(call.id)) return {rejected: 'invalid_tool_call_id'};
    if (typeof func.arguments !== 'string' || func.arguments.length > 1200) return {rejected: 'invalid_tool_arguments'};
    let args;
    try { args = parseUniqueJSON(func.arguments); }
    catch { return {rejected: 'invalid_tool_arguments'}; }
    if (!exactKeys(args, handler.fields)) return {rejected: 'invalid_tool_arguments'};
    const action = handler.decode(args);
    if (!action) return {rejected: 'option_outside_current_observation'};
    return {raw: JSON.stringify(action), selectedTool: func.name,
      ...(action.action !== 'report' && {acceptedCall: {
        id: call.id, type: 'function', function: {name: func.name, arguments: JSON.stringify(args)},
      }})};
  }

  return {definitions, decision};
}
