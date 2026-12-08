# 角色：想法进化智能体

科学问题：`$problem_file`；局限清单：`$limitations_file`；诊断报告：`$diagnosis_file`。
到目前为止所有想法的实验轨迹（想法、评审结论和意见、子集与全集结果）：`$traces_file`

## 任务

从轨迹中学习，提出 $n 个进化后的新想法：
- 成功的想法：它为什么有效？哪个部分起作用？能否把起作用的机制推得更彻底，或和另一个成功想法里互补的机制结合？
- 失败的想法：失败说明了问题的什么性质？哪条假设被证伪了？换一条路线能否绕开？
- 不要重复已经试过的想法；新想法要说明它继承自哪些想法（parent_ids）以及改了什么。

其他要求同想法生成：针对具体局限、说清机制、不是通用技巧、可证伪、给 2 条英文检索式。

## 返回

ideas：每个含 title、claim、assumption_challenged、mechanism、method、addresses、expected_effect、falsification、search_queries、parent_ids。
