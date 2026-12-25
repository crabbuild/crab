// Test-only reference implementations. Inputs contain fixture text, never a
// provider, a registered extension function, or an executable workflow.
import { readFileSync } from 'node:fs';
import { parseWorkflow, convertWorkflowTemplate, NoOperationTraceWriter } from '@actions/workflow-parser';
import { parseAction } from '@actions/workflow-parser/actions/action-parser';
import { Lexer, Parser, Evaluator, data } from '@actions/expressions';

const { workflows, action, expressions, context } = JSON.parse(readFileSync(0, 'utf8'));
const trace = new NoOperationTraceWriter();
const plans = [];
const dispatchInputs = [];
for (const content of workflows) {
  const parsed = parseWorkflow({name: 'ci.yml', content}, trace);
  const model = parsed.value && await convertWorkflowTemplate(parsed.context, parsed.value);
  dispatchInputs.push(model?.events?.workflow_dispatch?.inputs);
  if (parsed.context.errors.getErrors().length) {
    plans.push(null);
    continue;
  }
  const { jobs } = JSON.parse(JSON.stringify(model), (_, token) => {
    if (token?.type === 2) return Object.fromEntries(token.map.map(({Key, Value}) => [Key, Value]));
    if (token?.type === 1) return token.seq;
    return token;
  });
  plans.push(jobs.map(job => ({
    id: job.id,
    needs: job.needs || [],
    uses: job.steps.flatMap(step => step.uses ? [step.uses] : []),
    matrix: job.strategy?.matrix || {}
  })));
}

const manifest = parseAction({name: 'action.yml', content: action}, trace);
const values = expressions.map(source => {
  const { tokens } = new Lexer(source).lex();
  const ast = new Parser(tokens, Object.keys(context), []).parse();
  return new Evaluator(ast, JSON.parse(JSON.stringify(context), data.reviver)).evaluate();
});
process.stdout.write(JSON.stringify({
  plans, dispatchInputs, values, actionErrors: manifest.context.errors.getErrors()
}, data.replacer));
