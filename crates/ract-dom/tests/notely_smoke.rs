use ract_dom::create_react_engine;

#[test]
fn notely_bundle_boots_and_renders_in_ract() {
    let handle = std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let css = include_str!("../../../../notely/dist-ract/bundle.css");
            let js = include_str!("../../../../notely/dist-ract/bundle.js");

            let engine = create_react_engine(css, js)
                .expect("Notely bundle should evaluate cleanly in Ract");
            let _ = engine
                .borrow_mut()
                .render_element(&engine)
                .expect("Notely should render first frame");
            for _ in 0..150 {
                std::thread::sleep(std::time::Duration::from_millis(2));
                if engine.borrow_mut().tick() {
                    let _ = engine.borrow_mut().render_element(&engine);
                }
            }
            let el = engine
                .borrow_mut()
                .render_element(&engine)
                .expect("Notely should render after async init");
            match el {
                aura_core::Element::Fragment(items) if items.is_empty() => {
                    panic!("Notely rendered an empty Fragment!");
                }
                other => {
                    fn find_images(e: &aura_core::Element, count: &mut usize) {
                        match e {
                            aura_core::Element::Image(img) => {
                                if *count < 5 {
                                    let opaque = img.rgba.chunks_exact(4).filter(|p| p[3] > 10).count();
                                    let non_zero_rgb = img.rgba.chunks_exact(4).filter(|p| p[0] > 0 || p[1] > 0 || p[2] > 0).count();
                                    println!("IMG #{}: {}x{}, total={}, opaque={}, rgb>0={}",
                                        *count, img.width, img.height, img.width * img.height, opaque, non_zero_rgb);
                                }
                                *count += 1;
                            }
                            aura_core::Element::Div { children, .. }
                            | aura_core::Element::Button { children, .. }
                            | aura_core::Element::Fragment(children) => {
                                for c in children { find_images(c, count); }
                            }
                            aura_core::Element::ScrollView(p) => {
                                for c in &p.children { find_images(c, count); }
                            }
                            _ => {}
                        }
                    }
                    let mut img_count = 0;
                    find_images(&other, &mut img_count);
                    println!("TOTAL IMAGES: {img_count}");

                    fn has_text(e: &aura_core::Element, target: &str) -> bool {
                        match e {
                            aura_core::Element::Span { text, .. } => text.trim() == target,
                            aura_core::Element::Div { children, .. }
                            | aura_core::Element::Button { children, .. }
                            | aura_core::Element::Fragment(children) => {
                                children.iter().any(|c| has_text(c, target))
                            }
                            aura_core::Element::ScrollView(p) => {
                                p.children.iter().any(|c| has_text(c, target))
                            }
                            // A measured or background node wraps the real element.
                            aura_core::Element::Measured(inner, _)
                            | aura_core::Element::Background(inner, _) => has_text(inner, target),
                            _ => false,
                        }
                    }

                    fn find_button(
                        e: &aura_core::Element,
                        target: &str,
                    ) -> Option<aura_core::ClickHandler> {
                        match e {
                            aura_core::Element::Button {
                                on_click: Some(cb),
                                children,
                                ..
                            } if children.iter().any(|c| has_text(c, target)) => {
                                Some(cb.clone())
                            }
                            aura_core::Element::Div { children, .. }
                            | aura_core::Element::Button { children, .. }
                            | aura_core::Element::Fragment(children) => {
                                for c in children {
                                    if let Some(cb) = find_button(c, target) {
                                        return Some(cb);
                                    }
                                }
                                None
                            }
                            aura_core::Element::ScrollView(p) => {
                                for c in &p.children {
                                    if let Some(cb) = find_button(c, target) {
                                        return Some(cb);
                                    }
                                }
                                None
                            }
                            // A measured or background node wraps the real element.
                            aura_core::Element::Measured(inner, _)
                            | aura_core::Element::Background(inner, _) => find_button(inner, target),
                            _ => None,
                        }
                    }

                    let mut current_el = other;
                    for route_label in [
                        "Notes",
                        "Tasks",
                        "Archive",
                        "Recent Activity",
                        "Settings",
                        "Home",
                    ] {
                        if let Some(cb) = find_button(&current_el, route_label) {
                            cb();
                            for _ in 0..30 {
                                std::thread::sleep(std::time::Duration::from_millis(2));
                                engine.borrow_mut().tick();
                            }
                            current_el = engine
                                .borrow_mut()
                                .render_element(&engine)
                                .unwrap_or_else(|err| {
                                    panic!("Failed rendering route {route_label}: {err}")
                                });
                            println!("NAVIGATED OK: {route_label}");
                        } else {
                            panic!("Could not find sidebar button for route: {route_label}");
                        }
                    }
                }
            }
        })
        .unwrap();
    handle.join().unwrap();
}
