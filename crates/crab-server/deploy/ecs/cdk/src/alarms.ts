import {
  type Stack, aws_cloudwatch as cloudwatch, aws_cloudwatch_actions as cwActions,
  aws_elasticloadbalancingv2 as elb, aws_sns as sns,
} from "aws-cdk-lib";
import { requireLocalArn } from "./settings";

export function attachAlbAlarms(
  stack: Stack, alb: elb.ApplicationLoadBalancer, targetGroup: elb.ApplicationTargetGroup,
  alarmTopicArn: string | undefined, healthyTargets: number,
) {
  if (!alarmTopicArn) return;
  requireLocalArn(alarmTopicArn, stack.account, stack.region);
  const topic = sns.Topic.fromTopicArn(stack, "AlarmTopic", alarmTopicArn);
  const action = new cwActions.SnsAction(topic);
  const unavailable = targetGroup.metrics.healthyHostCount({ statistic: "Minimum" }).createAlarm(stack, "NoHealthyTargets", {
    threshold: healthyTargets,
    evaluationPeriods: 2,
    comparisonOperator: cloudwatch.ComparisonOperator.LESS_THAN_THRESHOLD,
    treatMissingData: cloudwatch.TreatMissingData.BREACHING,
  });
  const errors = alb.metrics.httpCodeElb(elb.HttpCodeElb.ELB_5XX_COUNT, { statistic: "Sum" }).createAlarm(stack, "LoadBalancerErrors", {
    threshold: 1,
    evaluationPeriods: 2,
    comparisonOperator: cloudwatch.ComparisonOperator.GREATER_THAN_OR_EQUAL_TO_THRESHOLD,
    treatMissingData: cloudwatch.TreatMissingData.NOT_BREACHING,
  });
  unavailable.addAlarmAction(action);
  errors.addAlarmAction(action);
}
