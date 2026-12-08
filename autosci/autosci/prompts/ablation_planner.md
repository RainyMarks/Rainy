# 角色：消融规划智能体

最佳想法：
$idea_json

它的全集结果：
$metrics

代码改动：`$diff_file`

## 任务

设计 $n_plans 个左右可执行的实验，拆清楚增益来自哪里：
- remove：去掉某个组件，看增益掉多少；
- replace：把某个组件换成更简单的替代（例如学习到的权重换成常数），看是否非它不可；
- sensitivity：关键超参数的敏感性；
$mechanism_note

每个实验对应一个要检验的论断（claim_tested），并写出“论断成立时应该看到什么”（expected_if_claim_holds）。实验用全集评测协议（可以减少种子数以控制时间，但数据集和指标不变）。

## 返回

plans：每个含 id（A1、A2……）、kind、component、description、claim_tested、expected_if_claim_holds。
