# Nyra

Nyra 是面向玩家的个性化桌面助手。玩家把自己的经验写成策略，约定何时关注什么、需要补充哪些信息，以及可以采取哪些操作。

以规划中的队包报时为例，玩家在 Squad 打开小地图时，Nyra 读取队包复活时间。地图关闭后，玩家仍能在死亡时看到倒计时，也可以授权 Nyra 自动向小队报时。

## 产品规划

- [产品需求](docs/requirement/product.md)涵盖定时、图像与文本识别，可定制的反馈与操作界面，键鼠宏，以及 Agent 如何从行为样本生成策略。
- [场景与验收](docs/requirement/scenarios.md)描述 Squad 队包报时、进服发言、断箭反辐射机应对和 Agent 辅助编排。
- [系统设计](docs/requirement/system-design.md)按模块说明能力、协作协议和用户体验，并给出现有原型的演进路径。
- [可行性与工程改进](docs/requirement/improvements.md)对照现有代码，说明技术边界、模块职责和实施顺序。

## 当前原型

Windows 原型从 [strategy.json](strategy.json) 加载提示、观测与有序步骤。Rust 执行标准动作，复杂判断可引用 TypeScript 函数。上述游戏策略与 Agent 能力仍在规划中。

[运行与配置参考](docs/runtime.md) · [历史路线图](ROADMAP.md) · [早期识别与应对方案](docs/detection-reaction-minimal-loop.md)
