//! StepFun and Ant Ling. Step 5 Preview and the original Step 3.5 Flash have
//! different effort controls from the production and 2603 variants.

use super::*;

pub(super) fn family(id: &str, profile: &Profile<'_>, service: Service) -> Option<Family> {
    use Control::{Effort, Thinking};

    if service == Service::Ling && profile.api == Api::Responses {
        // Ant Ling publishes Chat Completions and Messages endpoints only.
        return Some(PLAIN);
    }
    Some(match id {
        // StepFun recommends high for everyday Step 5 requests and medium
        // for its three-level models. None of them takes an off switch.
        "step-5" => graded(LOW_TO_MAX, High, Effort),
        "step-5-preview" | "step-3.7-flash" => graded(LOW_TO_HIGH, Medium, Effort),
        "step-3.5-flash-2603" => graded(&[LOW, HIGH], High, Effort),
        "step-3.5-flash" | "step-3" => FIXED,
        // Keep older IDs for saved profiles and deployments serving the open weights.
        "ring-2.6-1t" => graded(&[HIGH, XHIGH], High, Effort),
        "ring-1t" | "ring-2.5-1t" => FIXED,
        "ling-1t" | "ling-2.5-1t" | "ling-2.6-1t" | "ling-2.6-flash" => PLAIN,
        // The 3.3 Chat integration documents the switch. The Messages
        // reference currently lists 3.0, 3.1 and 3.2 only.
        "ling-3.3-flash" if service == Service::Ling && profile.api == Api::Anthropic => FIXED,
        "ling-3.0-tiny" | "ling-3.0-flash" | "ling-3.0-flash-vl" | "ling-3.1-flash" | "ling-3.2-air" | "ling-3.2-flash" | "ling-3.3-flash" => {
            let control = if service == Service::Local && profile.api == Api::Completions { Control::Template } else { Thinking { keep: false } };
            graded(TOGGLE, High, control)
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(api: Api, base_url: &str, model: &str) -> Reasoning {
        reasoning(&Profile { api, base_url, provider: "custom", model, thinking_format: None, local: false, reasoning: false })
    }

    #[test]
    fn step_variants_never_send_none() {
        for api in [Api::Completions, Api::Anthropic, Api::Responses] {
            for (model, levels, default) in [
                ("Step-5", LOW_TO_MAX, High),
                ("step-5-preview", LOW_TO_HIGH, Medium),
                ("step-3.7-flash", LOW_TO_HIGH, Medium),
                ("step-3.5-flash-2603", &[LOW, HIGH], High),
            ] {
                let step = options(api, "https://api.stepfun.com/v1", model);
                assert_eq!(step.levels, levels, "{api:?} {model}");
                assert_eq!(step.control, if api == Api::Responses { Control::StepResponses } else { Control::Effort });
                assert_eq!(step.choose(None), Some(default));
                assert_eq!(step.resolve(Off), Some(Low));
                assert_eq!(step.wire(Off), None);
            }
        }
        let base = options(Api::Completions, "https://api.stepfun.ai/step_plan/v1", "step-3.5-flash");
        assert!(base.always && base.levels.is_empty());
    }

    #[test]
    fn ling_switch_and_ring_effort_are_distinct() {
        let url = "https://api.ant-ling.com/v1";
        for api in [Api::Completions, Api::Anthropic] {
            let ring = options(api, url, "Ring-2.6-1T");
            assert_eq!(ring.control, Control::Effort);
            assert_eq!(ring.levels, &[HIGH, XHIGH]);
            assert_eq!(ring.choose(None), Some(High));
            for model in ["Ling-3.0-tiny", "Ling-3.1-flash", "Ling-3.2-air", "Ling-3.2-flash"] {
                let ling = options(api, url, model);
                assert!(ling.toggle());
                assert_eq!(ling.wire(High), Some(Wire::On));
                assert_eq!(ling.choose(None), Some(High));
            }
        }
        assert!(options(Api::Completions, url, "Ling-3.3-flash").toggle());
        assert!(!options(Api::Anthropic, url, "Ling-3.3-flash").adjustable());
        assert!(!options(Api::Responses, url, "Ling-3.2-air").adjustable());
        let local = options(Api::Completions, "http://127.0.0.1:8000/v1", "inclusionAI/Ling-3.3-flash");
        assert!(local.toggle());
        assert_eq!(local.control, Control::Template);
    }
}
