use super::*;

pub(super) fn family(id: &str, profile: &Profile<'_>, service: Service) -> Option<Family> {
    use Control::{AdaptiveSwitch, Effort};

    if let Some(model) = id.strip_prefix("grok-") {
        // xAI's deprecated Messages endpoint does not take output_config.effort.
        if model.contains("non-reasoning") || matches!(model, "3" | "3-latest") {
            return Some(PLAIN);
        }
        if service == Service::Xai && profile.api == Api::Anthropic {
            return Some(FIXED);
        }
        // The reasoning guide lists effective levels. For example, 4.5 accepts xhigh as high.
        return Some(match model.split_once('-').unwrap_or((model, "")) {
            ("5", "beta" | "beta-latest") => graded(&[LOW, MEDIUM, HIGH, MAX], Medium, Effort),
            ("4.7" | "4.6", _) => graded(LOW_TO_XHIGH, High, Effort),
            ("4.5", _) | ("build", "latest") => graded(LOW_TO_HIGH, High, Effort),
            ("4.3", _) => graded(&[OFF, LOW, MEDIUM], Low, Effort),
            // On 4.20-multi-agent, effort controls agent count, not reasoning depth.
            _ => FIXED,
        });
    }

    Some(match id {
        // MiniMax lists its Internal Model only for Messages and Responses.
        "minimax-internal-model" if profile.api == Api::Completions => PLAIN,
        "minimax-m4" | "minimax-m4-highspeed" | "minimax-m3.1-flash" | "minimax-internal-model" => graded(LOW_TO_MAX, Max, Effort),
        "minimax-m3" => graded(TOGGLE, if profile.api == Api::Completions { High } else { Off }, AdaptiveSwitch),
        _ if id.starts_with("minimax-m2") => FIXED,
        // MiniMax's hosted DeepSeek accepts all five effort names in addition to off.
        "deepseek-flash" if service == Service::MiniMax => graded(NONE_TO_MAX, High, Control::Thinking { keep: false }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn for_model(api: Api, base_url: &str, model: &str) -> Reasoning {
        reasoning(&Profile { api, base_url, provider: "test", model, thinking_format: None, local: false, reasoning: false })
    }

    #[test]
    fn grok_effort_depends_on_the_model_and_protocol() {
        let xai = "https://api.x.ai/v1";
        for api in [Api::Responses, Api::Completions] {
            let get = |model| for_model(api, xai, model);
            let beta = get("grok-5-beta");
            assert_eq!(beta.levels().collect::<Vec<_>>(), [Low, Medium, High, Max]);
            assert_eq!(beta.default, Some(Medium));
            assert_eq!(beta.wire(Max), Some(Wire::Effort("max")));
            assert_eq!(get("grok-4.7-latest").levels, LOW_TO_XHIGH);
            assert_eq!(get("grok-4.6").levels, LOW_TO_XHIGH);
            assert_eq!(get("grok-4.5").levels, LOW_TO_HIGH);
            assert_eq!(get("grok-build-latest"), get("grok-4.5"));
            assert_eq!(get("grok-4.3").levels, &[OFF, LOW, MEDIUM]);
            assert_eq!(get("grok-4.3").default, Some(Low));
            assert!(get("grok-4.20-multi-agent").always);
            assert_eq!(get("grok-4.20-0309-non-reasoning"), Reasoning::NONE);
        }
        assert!(!for_model(Api::Anthropic, xai, "grok-4.7").adjustable());
    }

    #[test]
    fn minimax_switch_and_depth_are_separate() {
        let direct = "https://api.minimax.io";
        for api in [Api::Completions, Api::Anthropic, Api::Responses] {
            for model in ["MiniMax-M4", "MiniMax-M4-Highspeed", "MiniMax-M3.1-Flash"] {
                let found = for_model(api, direct, model);
                assert_eq!(found.levels, LOW_TO_MAX);
                assert_eq!(found.default, Some(Max));
                assert_eq!(found.wire(Off), None);
            }
            let m3 = for_model(api, direct, "MiniMax-M3");
            assert!(m3.toggle());
            assert_eq!(m3.default, Some(if api == Api::Completions { High } else { Off }));
            assert_eq!(m3.control, if api == Api::Responses { Control::ResponsesEffort } else { Control::AdaptiveSwitch });
            assert!(for_model(api, direct, "MiniMax-M2.7").always);
            let internal = for_model(api, "https://api.minimax.cn", "MiniMax-Internal-Model");
            assert_eq!(internal.adjustable(), api != Api::Completions);
        }
        let hosted = for_model(Api::Completions, "https://dashscope.aliyuncs.com/compatible-mode/v1", "MiniMax/MiniMax-M3");
        assert_eq!(hosted.control, Control::AdaptiveSwitch);
        assert_eq!(hosted.default, Some(High));
        assert_eq!(for_model(Api::Completions, direct, "DeepSeek-Flash").levels, NONE_TO_MAX);
        assert_eq!(for_model(Api::Completions, "https://api.deepseek.com", "deepseek-flash").levels, NONE_LOW_HIGH_MAX);
    }
}
