# bevy-flash-guard-demo

配套文章《用 WESL 给 Bevy 2D 爆炸加防频闪滤镜》的最小可运行验证工程（锁定 **Bevy 0.20.1**）。

## 核心内容

- 使用 `FullscreenMaterial` + `FullscreenMaterialPlugin` 在 `Core2d` / `Core2dSystems::PostProcess`（`tonemapping` 之后）挂载 2D 全屏后处理；
- CPU 侧维护 1.0 秒滑窗闪光预算（参考 WCAG 2.2 相对亮度跳变与 3 次/秒阈值），单发爆炸零干预，连续叠加时快攻压制、停爆后慢放回落；
- GPU 侧 WESL 片元着色器（`assets/shaders/flash_guard.wesl`）执行高亮软膝盖压缩与饱和红闪专项去饱和，并支持实时分屏对比。

## 运行方式

```bash
# 交互演示模式
cargo run
```

交互快捷键：
- `Space`：在屏幕中心触发一次单发爆炸
- `M`：切换单发模式（`SingleBurst`）与高频连爆模式（`ChainOverload`）
- `C`：开关左右分屏对比（左 Raw / 右 Filtered）
- `G`：开关防频闪保护

```bash
# 确定性脚本截图与帧间亮度采样（输出至 capture/）
cargo run -- --capture
```

> 声明：本项目仅作游戏渲染与无障碍交互工程演示，并非医疗设备，不能替代针对光敏性癫痫的专业医疗或合规认证。
