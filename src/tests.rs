use super::*;
use std::{
    cell::Cell,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

fn context() -> egui::Context {
    let ctx = egui::Context::default();
    ctx.options_mut(|options| options.max_passes = 1.try_into().unwrap());
    ctx
}
fn run<'a>(
    ctx: &egui::Context,
    gui: &mut Dgui,
    size: [f32; 2],
    events: Vec<egui::Event>,
    build: impl FnOnce(&mut Ui<'_, 'a>),
) {
    let mut build = Some(build);
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            events,
            ..Default::default()
        },
        |host| gui.show(host, build.take().unwrap()),
    )
    .drop_without_applying_deltas();
}
fn pointer(pos: egui::Pos2, pressed: bool) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        },
    ]
}

#[test]
fn disabled_tree_preserves_host_opacity() {
    let ctx = context();
    let mut gui = Dgui::new();
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            ..Default::default()
        },
        |host| {
            host.disable();
            let opacity = host.painter().opacity();
            gui.show(host, |ui| {
                ui.add(Frame::text("First"));
                ui.add(Frame::text("Second"));
            });
            assert_eq!(host.painter().opacity(), opacity);
        },
    )
    .drop_without_applying_deltas();
}

#[test]
fn frame_clipping_preserves_native_controls_outside_the_tree() {
    let ctx = context();
    let mut gui = Dgui::new();
    let clicks = Cell::new(0);
    let position = egui::pos2(120.0, 20.0);

    for events in [vec![], pointer(position, true), pointer(position, false)] {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                events,
                ..Default::default()
            },
            |host| {
                gui.show_styled(
                    host,
                    Style::column()
                        .width(60.0)
                        .height(40.0)
                        .overflow(Overflow::Clip),
                    |ui| {
                        ui.add(
                            Frame::text("Clipped content")
                                .width(180.0)
                                .height(30.0)
                                .shrink(0.0),
                        );
                    },
                );
                let response = host.put(
                    Rect::from_min_size(egui::pos2(100.0, 5.0), egui::vec2(80.0, 30.0)),
                    egui::Button::new("Outside"),
                );
                if response.clicked() {
                    clicks.set(clicks.get() + 1);
                }
            },
        )
        .drop_without_applying_deltas();
    }

    assert_eq!(clicks.get(), 1);
}

#[test]
fn fractional_intrinsic_extents_reach_canvas_without_logical_pixel_rounding() {
    for pixels_per_point in [1.0, 1.25, 2.0] {
        let ctx = context();
        ctx.set_pixels_per_point(pixels_per_point);
        let mut gui = Dgui::new();
        let content_size = Cell::new(egui::Vec2::ZERO);
        run(&ctx, &mut gui, [300.0, 200.0], vec![], |ui| {
            ui.add(
                Frame::new()
                    .padding(6.25)
                    .align(Align::Start)
                    .children(|ui| {
                        ui.add(Frame::canvas(
                            |_, _| [26.8, 18.4],
                            |canvas| content_size.set(canvas.content_rect.size()),
                        ));
                    }),
            );
        });
        let size = content_size.get();
        // A text canvas lays out again at the resolved width. Reducing even a
        // fraction of a point can introduce an extra line after height layout.
        assert!(
            (size.x - 26.8).abs() < 0.0001,
            "{pixels_per_point}: {size:?}"
        );
        assert!(
            (size.y - 18.4).abs() < 0.0001,
            "{pixels_per_point}: {size:?}"
        );
    }
}
fn near(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1.1, "{actual} != {expected}");
}

#[test]
fn read_guards_allow_shared_access_and_release_conflict_tracking_on_drop() {
    run(&context(), &mut Dgui::new(), [100.0, 100.0], vec![], |ui| {
        let state = ui.state("value", || vec![1, 2]);
        let first = state.read();
        let second = state.read();
        assert_eq!(first.len(), 2);
        assert_eq!(&*first, &*second);
        assert_eq!(state.with(Vec::len), 2);
        assert!(catch_unwind(AssertUnwindSafe(|| state.set(vec![3]))).is_err());
        drop(first);
        assert!(catch_unwind(AssertUnwindSafe(|| state.set(vec![3]))).is_err());
        drop(second);
        state.set(vec![3]);
        assert_eq!(&*state.read(), &[3]);
        state.update(|_| {
            assert!(catch_unwind(AssertUnwindSafe(|| state.read())).is_err());
        });
        assert_eq!(state.get(), vec![3]);
    });
}

#[test]
#[should_panic]
fn read_guard_rejects_unmounted_state() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut state = None;
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
        ui.scope("child", |ui| state = Some(ui.state("value", || 1)));
    });
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |_| {});
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |_| {});
    let state = state.unwrap();
    let _guard = state.read();
}

#[test]
fn a_scope_can_return_after_a_discard_with_its_draft_and_task() {
    let ctx = context();
    ctx.options_mut(|options| options.max_passes = 2.try_into().unwrap());
    let mut gui = Dgui::new();
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ready_task = ready.clone();
    let wake = Arc::new(std::sync::Mutex::new(None));
    let task_wake = wake.clone();
    let mut saved = None;
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
        ui.scope("draft", |ui| {
            let draft = ui.state("value", || 1);
            saved = Some(draft);
            ui.tasks().spawn(async move {
                std::future::poll_fn(|cx| {
                    *task_wake.lock().unwrap() = Some(cx.waker().clone());
                    if ready_task.load(Ordering::Relaxed) {
                        std::task::Poll::Ready(())
                    } else {
                        std::task::Poll::Pending
                    }
                })
                .await;
                draft.set(42);
            });
        });
    });
    ready.store(true, Ordering::Relaxed);
    wake.lock().unwrap().take().unwrap().wake();
    ctx.run_ui(egui::RawInput::default(), |host| {
        if ctx.current_pass_index() == 0 {
            gui.show(host, |_| {});
            assert_eq!(saved.unwrap().get(), 1);
            ctx.request_discard("reveal the draft");
        } else {
            gui.show(host, |ui| {
                ui.scope("draft", |ui| {
                    assert_eq!(ui.state("value", || 0).get(), 1);
                })
            });
        }
    })
    .drop_without_applying_deltas();
    assert_eq!(saved.unwrap().get(), 42);
}

#[test]
fn runtime_and_state_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Dgui>();
    assert_send_sync::<State<String>>();
    assert_send_sync::<Tasks>();
    fn assert_copy<T: Copy>() {}
    assert_copy::<Tasks>();
}

#[test]
fn scoped_tasks_start_once_wake_and_pause_between_draws() {
    use std::task::Poll;
    let ctx = context();
    let mut gui = Dgui::new();
    let started = Arc::new(AtomicUsize::new(0));
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wake = Arc::new(std::sync::Mutex::new(None::<std::task::Waker>));
    let counter = Cell::new(None);
    let mut mount = || {
        run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
            ui.scope("wallet", |ui| {
                let value = ui.state("value", || 0);
                counter.set(Some(value));
                let started = started.clone();
                let ready = ready.clone();
                let wake = wake.clone();
                ui.tasks().spawn_once("refresh", move || {
                    started.fetch_add(1, Ordering::Relaxed);
                    async move {
                        std::future::poll_fn(|cx| {
                            *wake.lock().unwrap() = Some(cx.waker().clone());
                            if ready.load(Ordering::Relaxed) {
                                Poll::Ready(())
                            } else {
                                Poll::Pending
                            }
                        })
                        .await;
                        value.set(42);
                    }
                });
            });
        });
    };
    mount();
    mount();
    assert_eq!(started.load(Ordering::Relaxed), 1);
    ready.store(true, Ordering::Relaxed);
    wake.lock().unwrap().take().unwrap().wake();
    // Waking does not poll a minimized runtime.
    assert_eq!(counter.get().unwrap().get(), 0);
    mount();
    mount();
    drop(mount);
    assert_eq!(counter.get().unwrap().get(), 42);
    assert_eq!(started.load(Ordering::Relaxed), 1);
}

#[test]
fn unmount_cancels_tasks_before_states_and_stale_handles_cannot_spawn() {
    struct OnDrop(State<usize>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.update(|value| *value += 1);
        }
    }
    let ctx = context();
    let mut gui = Dgui::new();
    let mut tasks = None;
    let mut parent = None;
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
        let value = ui.state("value", || 0);
        parent = Some(value);
        ui.scope("child", |ui| {
            let handle = ui.tasks();
            tasks = Some(handle);
            let guard = OnDrop(value);
            handle.spawn(async move {
                let _guard = guard;
                std::future::pending::<()>().await;
            });
        });
    });
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |_| {});
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |_| {});
    assert_eq!(parent.unwrap().get(), 1);
    tasks.unwrap().spawn(async { panic!("unmounted task ran") });
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
        ui.scope("child", |ui| {
            ui.tasks();
            tasks
                .unwrap()
                .spawn(async { panic!("stale task reached a new mount") });
            tasks.unwrap().spawn_once("stale", || async {
                panic!("stale keyed task reached a new mount")
            });
        });
    });
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |_| {});
}

#[test]
fn state_updates_are_synchronized_across_threads() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut handle = None;
    run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
        handle = Some(ui.state("counter", || 0));
    });
    let handle = handle.unwrap();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(move || {
                for _ in 0..100 {
                    handle.update(|value| *value += 1);
                }
            });
        }
    });
    assert_eq!(handle.get(), 400);
}

#[test]
fn callbacks_dispatch_clicks_once() {
    let ctx = context();
    let mut gui = Dgui::new();
    let clicks = Cell::new(0);
    let responses = Cell::new(0);
    for events in [
        vec![],
        pointer(egui::pos2(10.0, 10.0), true),
        pointer(egui::pos2(10.0, 10.0), false),
    ] {
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |host| {
                gui.show(host, |ui| {
                    ui.add(
                        button("click")
                            .on_click(|| clicks.set(clicks.get() + 1))
                            .on_response(|response| {
                                if response.clicked() {
                                    responses.set(responses.get() + 1);
                                }
                            }),
                    );
                });
            },
        )
        .drop_without_applying_deltas();
    }
    assert_eq!(clicks.get(), 1);
    assert_eq!(responses.get(), 1);
}

#[test]
fn responses_report_current_bounds_and_held_state_each_frame() {
    let ctx = context();
    let mut gui = Dgui::new();
    let observations = std::cell::RefCell::new(Vec::new());
    for events in [vec![], pointer(egui::pos2(10.0, 10.0), true)] {
        observations.borrow_mut().clear();
        ctx.run_ui(
            egui::RawInput {
                events,
                ..Default::default()
            },
            |host| {
                gui.show(host, |ui| {
                    ui.add(
                        Frame::new()
                            .width(100.0)
                            .height(30.0)
                            .clickable(true)
                            .on_response(|response| {
                                observations.borrow_mut().push((
                                    response.rect.width(),
                                    response.is_pointer_button_down_on(),
                                ))
                            }),
                    );
                });
            },
        )
        .drop_without_applying_deltas();
    }
    assert_eq!(&*observations.borrow(), &[(100.0, true)]);
}

#[test]
fn disabled_container_disables_native_and_composed_descendants() {
    let ctx = context();
    let mut gui = Dgui::new();
    let clicks = Cell::new(0);
    for events in [
        vec![],
        pointer(egui::pos2(10.0, 10.0), true),
        pointer(egui::pos2(10.0, 10.0), false),
    ] {
        run(&ctx, &mut gui, [400.0, 300.0], events, |ui| {
            ui.add(Frame::new().enabled(false).children(|ui| {
                ui.add(button("disabled").on_click(|| clicks.set(clicks.get() + 1)));
                ui.add(Frame::egui_canvas([100.0, 30.0], |ui| {
                    assert!(!ui.is_enabled())
                }));
            }));
        });
    }
    assert_eq!(clicks.get(), 0);
}

#[test]
fn state_is_copy_even_for_non_copy_values_and_initializes_once() {
    let ctx = context();
    let mut gui = Dgui::new();
    let calls = Cell::new(0);
    let mut handle = None;
    for _ in 0..3 {
        run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
            let state = ui.state("name", || {
                calls.set(calls.get() + 1);
                String::from("A")
            });
            let copy = state;
            copy.update(|name| name.push('!'));
            assert_eq!(copy.get(), state.get());
            handle = Some(state);
        });
    }
    assert_eq!(calls.get(), 1);
    assert_eq!(handle.unwrap().get(), "A!!!");
}

#[test]
fn keyed_scopes_survive_reordering_and_release_values_on_unmount() {
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let ctx = context();
    let mut gui = Dgui::new();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut handles = HashMap::new();
    for keys in [[1, 2], [2, 1]] {
        run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
            for key in keys {
                ui.scope(key, |ui| {
                    let value = ui.state("value", || key * 10);
                    ui.state("drop", || DropCounter(drops.clone()));
                    value.update(|value| *value += 1);
                    handles.insert(key, value);
                });
            }
        });
    }
    assert_eq!(handles[&1].get(), 12);
    assert_eq!(handles[&2].get(), 22);
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let stale = handles[&2];
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.scope(1, |_| {})
    });
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.scope(1, |_| {})
    });
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(stale.0.try_read().is_err());
    assert_eq!(handles[&1].get(), 12);
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.scope(1, |_| {});
        ui.scope(2, |ui| assert_eq!(ui.state("value", || 20).get(), 20));
    });
    assert!(stale.0.try_read().is_err());
    drop(gui);
    assert_eq!(drops.load(Ordering::Relaxed), 2);
    assert!(handles[&1].0.try_read().is_err());
}

#[test]
fn runtimes_are_independent_and_unrelated_states_can_be_borrowed_together() {
    let ctx = context();
    let mut first = Dgui::new();
    let mut second = Dgui::new();
    let mut handle = None;
    run(&ctx, &mut first, [400.0, 300.0], vec![], |ui| {
        let a = ui.state("a", || 1);
        let b = ui.state("b", || 2);
        a.update(|value| *value += b.get());
        assert_eq!(a.get(), 3);
        assert!(catch_unwind(AssertUnwindSafe(|| a.update(|_| a.set(5)))).is_err());
        handle = Some(a);
    });
    run(&ctx, &mut second, [400.0, 300.0], vec![], |ui| {
        assert_eq!(ui.state("a", || 100).get(), 100);
    });
    assert_eq!(handle.unwrap().get(), 3);
}

#[test]
#[should_panic(expected = "duplicate sibling scope key")]
fn duplicate_scope_keys_fail_clearly() {
    run(&context(), &mut Dgui::new(), [400.0, 300.0], vec![], |ui| {
        ui.scope("same", |_| {});
        ui.scope("same", |_| {});
    });
}

#[test]
#[should_panic(expected = "different type")]
fn a_state_key_cannot_change_type() {
    let ctx = context();
    let mut gui = Dgui::new();
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.state("same", || 1);
    });
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.state("same", String::new);
    });
}

#[test]
#[should_panic(expected = "duplicate state key")]
fn duplicate_state_keys_across_layout_containers_fail_clearly() {
    run(&context(), &mut Dgui::new(), [400.0, 300.0], vec![], |ui| {
        ui.state("pending", || false);
        ui.frame(Style::column(), |ui| {
            ui.state("pending", || false);
        });
    });
}

#[test]
fn state_keys_are_independent_between_scopes_and_reused_across_draws() {
    let ctx = context();
    let mut gui = Dgui::new();
    for draw in 0..2 {
        run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
            let parent = ui.state("value", || 0);
            assert_eq!(parent.get(), draw);
            parent.update(|value| *value += 1);
            ui.scope("child", |ui| {
                let child = ui.state("value", || 10);
                assert_eq!(child.get(), 10 + draw);
                child.update(|value| *value += 1);
            });
        });
    }
}

#[test]
fn flex_grow_padding_and_leaf_constraints_share_the_frame_model() {
    let mut gui = Dgui::new();
    run(&context(), &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.frame(Style::row().width(300.0).padding(10.0).gap(10.0), |ui| {
            ui.add(
                Frame::text("fixed").style(Style::default().width(80.0).shrink(0.0).padding(5.0)),
            );
            ui.add(button("grow").style(Style::default().width(0.0).grow(1.0).padding(5.0)));
        });
    });
    let container = gui.last_layout[1].1;
    let fixed = gui.last_layout[2].1;
    let grow = gui.last_layout[3].1;
    near(container.width(), 300.0);
    near(fixed.left(), container.left() + 10.0);
    near(fixed.width(), 80.0);
    near(grow.left(), fixed.right() + 10.0);
    near(grow.width(), 190.0);
    near(grow.right(), container.right() - 10.0);
}

#[test]
fn text_and_flex_items_wrap_when_the_viewport_narrows() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut heights = vec![];
    for width in [600.0, 220.0] {
        run(&ctx, &mut gui, [width, 600.0], vec![], |ui| {
            ui.frame(Style::column().gap(10.0), |ui| {
                ui.add(Frame::text("A paragraph with enough words to require several lines in the narrower viewport."));
                ui.frame(Style::row().wrap(true).gap(10.0), |ui| {
                    for _ in 0..2 { ui.add(Frame::text("card").style(Style::default().width(150.0).shrink(0.0))); }
                });
            });
        });
        heights.push(gui.last_layout[2].1.height());
        if width > 300.0 {
            near(gui.last_layout[4].1.top(), gui.last_layout[5].1.top());
        } else {
            assert!(gui.last_layout[5].1.top() > gui.last_layout[4].1.bottom());
        }
    }
    assert!(heights[1] > heights[0]);
}

#[test]
fn canvas_runs_once_after_layout_with_padding_and_clipping() {
    let mut gui = Dgui::new();
    let calls = Cell::new(0);
    run(&context(), &mut gui, [400.0, 300.0], vec![], |ui| {
        assert_eq!(calls.get(), 0);
        ui.frame(
            Style::default()
                .width(100.0)
                .height(80.0)
                .padding(10.0)
                .overflow(Overflow::Clip),
            |ui| {
                ui.add(
                    Frame::egui_canvas([150.0, 100.0], |canvas| {
                        calls.set(calls.get() + 1);
                        near(canvas.max_rect().width(), 140.0);
                        assert!(canvas.clip_rect().right() <= 100.0);
                        near(canvas.max_rect().left(), 15.0);
                    })
                    .style(
                        Style::default()
                            .width(150.0)
                            .height(100.0)
                            .padding(5.0)
                            .shrink(0.0),
                    ),
                );
            },
        );
        assert_eq!(calls.get(), 0);
    });
    assert_eq!(calls.get(), 1);
}

#[test]
fn click_dispatch_is_once_and_after_rendering_and_allows_borrowed_callbacks() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut external_calls = 0;
    let mut observed = Vec::new();
    let mut handle = None;
    let mut pos = egui::pos2(10.0, 10.0);
    for phase in 0..4 {
        let events = match phase {
            1 => pointer(pos, true),
            2 => pointer(pos, false),
            _ => vec![],
        };
        run(&ctx, &mut gui, [400.0, 300.0], events, |ui| {
            let count = ui.state("count", || 0);
            handle = Some(count);
            let external_calls = &mut external_calls;
            ui.add(button("increment").on_click(move || {
                *external_calls += 1;
                count.update(|n| *n += 1);
            }));
            let observed = &mut observed;
            ui.add(Frame::egui_canvas([20.0, 20.0], move |_| {
                observed.push(count.get())
            }));
        });
        pos = gui.last_layout[1].1.center();
    }
    assert_eq!(external_calls, 1);
    assert_eq!(handle.unwrap().get(), 1);
    assert_eq!(observed, [0, 0, 0, 1]);
}

#[test]
fn text_edit_focus_and_state_follow_keyed_scopes_and_reset_on_remount() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut states = HashMap::new();
    let build = |ui: &mut Ui<'_, '_>, keys: &[u32], states: &mut HashMap<u32, State<String>>| {
        for &key in keys {
            ui.scope(key, |ui| {
                let name = ui.state("name", String::new);
                states.insert(key, name);
                ui.add(text_input(name));
            });
        }
    };
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        build(ui, &[1, 2], &mut states)
    });
    let (first_id, first_rect) = gui.last_layout[1];
    let second_id = gui.last_layout[2].0;
    for pressed in [true, false] {
        run(
            &ctx,
            &mut gui,
            [400.0, 300.0],
            pointer(first_rect.center(), pressed),
            |ui| build(ui, &[1, 2], &mut states),
        );
    }
    assert_eq!(ctx.memory(|mem| mem.focused()), Some(first_id));
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![egui::Event::Text("Ada".into())],
        |ui| build(ui, &[1, 2], &mut states),
    );
    assert_eq!(states[&1].get(), "Ada");
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![egui::Event::Text("!".into())],
        |ui| build(ui, &[2, 1], &mut states),
    );
    assert_eq!(gui.last_layout[1].0, second_id);
    assert_eq!(gui.last_layout[2].0, first_id);
    assert_eq!(ctx.memory(|mem| mem.focused()), Some(first_id));
    assert_eq!(states[&1].get(), "Ada!");
    assert_eq!(states[&2].get(), "");
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        build(ui, &[2], &mut states)
    });
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        build(ui, &[1, 2], &mut states)
    });
    assert_ne!(gui.last_layout[1].0, first_id);
    assert_eq!(states[&1].get(), "");
}

#[test]
fn canvas_button_interacts_in_padding_but_respects_ancestor_clipping() {
    let ctx = context();
    let mut gui = Dgui::new();
    let mut clicks = 0;
    let events = [
        vec![],
        pointer(egui::pos2(3.0, 3.0), true),
        pointer(egui::pos2(3.0, 3.0), false),
        pointer(egui::pos2(90.0, 10.0), true),
        pointer(egui::pos2(90.0, 10.0), false),
    ];
    for events in events {
        run(&ctx, &mut gui, [400.0, 300.0], events, |ui| {
            ui.frame(
                Style::column()
                    .width(60.0)
                    .height(50.0)
                    .overflow(Overflow::Clip),
                |ui| {
                    ui.add(
                        button("click")
                            .style(
                                Style::default()
                                    .width(120.0)
                                    .height(40.0)
                                    .padding(10.0)
                                    .shrink(0.0),
                            )
                            .on_click(|| clicks += 1),
                    );
                },
            );
        });
    }
    assert_eq!(clicks, 1);
}

#[test]
fn nested_frame_clicks_target_the_deepest_interactive_frame_and_exclude_margins() {
    let ctx = context();
    let mut gui = Dgui::new();
    let outer = Cell::new(0);
    let inner = Cell::new(0);
    let outer_ref = &outer;
    let inner_ref = &inner;
    let build = move || {
        Frame::new()
            .width(180.0)
            .height(100.0)
            .padding(12.0)
            .margin(10.0)
            .on_click(move || outer_ref.set(outer_ref.get() + 1))
            .children(move |ui| {
                ui.add(
                    button("child")
                        .width(80.0)
                        .height(40.0)
                        .on_click(move || inner_ref.set(inner_ref.get() + 1)),
                )
            })
    };
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| ui.add(build()));
    let child_pos = gui.last_layout[2].1.center();
    let padding_pos = gui.last_layout[1].1.min + egui::vec2(3.0, 3.0);
    for pos in [child_pos, padding_pos, egui::pos2(2.0, 2.0)] {
        for pressed in [true, false] {
            run(
                &ctx,
                &mut gui,
                [400.0, 300.0],
                pointer(pos, pressed),
                |ui| ui.add(build()),
            );
        }
    }
    assert_eq!(inner.get(), 1);
    assert_eq!(outer.get(), 1);
}

#[test]
fn all_frame_constructors_share_padding_border_margin_and_sizing() {
    let ctx = context();
    let mut gui = Dgui::new();
    let content = Cell::new(Rect::ZERO);
    run(&ctx, &mut gui, [400.0, 500.0], vec![], |ui| {
        let text = ui.state("text", || String::from("editor"));
        let frames: Vec<Frame<'_>> = vec![
            button("button"),
            text_input(text),
            Frame::canvas(
                |_, _| [10.0, 10.0],
                |canvas| content.set(canvas.content_rect),
            ),
        ];
        for frame in frames {
            ui.add(
                frame
                    .width(120.0)
                    .height(60.0)
                    .padding(8.0)
                    .margin(7.0)
                    .border(2.0, Color::rgb(80, 90, 100))
                    .shrink(0.0),
            );
        }
    });
    let rects: Vec<_> = [1, 3, 4].map(|index| gui.last_layout[index].1).into();
    for rect in &rects {
        near(rect.left(), 7.0);
        near(rect.width(), 120.0);
        near(rect.height(), 60.0);
    }
    near(rects[1].top() - rects[0].bottom(), 14.0);
    near(rects[2].top() - rects[1].bottom(), 14.0);
    near(content.get().left() - rects[2].left(), 10.0);
    near(content.get().width(), 100.0);
    near(content.get().height(), 40.0);
}

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }
}

#[test]
fn focusable_frames_activate_with_keyboard_and_pointer_only_frames_do_not_take_tab_focus() {
    let ctx = context();
    let mut gui = Dgui::new();
    let activations = Cell::new(0);
    let focused = Cell::new(0);
    let activations_ref = &activations;
    let focused_ref = &focused;
    let frames = move || {
        [
            Frame::text("pointer only").on_click(|| panic!("pointer-only frame activated")),
            button("keyboard")
                .on_click(move || activations_ref.set(activations_ref.get() + 1))
                .on_focus(move || focused_ref.set(focused_ref.get() + 1)),
        ]
    };
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        for frame in frames() {
            ui.add(frame);
        }
    });
    let button_id = gui.last_layout[2].0.with("frame");
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![key(egui::Key::Tab)],
        |ui| {
            for frame in frames() {
                ui.add(frame);
            }
        },
    );
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        for frame in frames() {
            ui.add(frame);
        }
    });
    assert_eq!(ctx.memory(|m| m.focused()), Some(button_id));
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![key(egui::Key::Enter)],
        |ui| {
            for frame in frames() {
                ui.add(frame);
            }
        },
    );
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![key(egui::Key::Space)],
        |ui| {
            for frame in frames() {
                ui.add(frame);
            }
        },
    );
    assert_eq!(activations.get(), 2);
    assert_eq!(focused.get(), 1);
}

#[test]
fn editor_frame_handlers_cooperate_with_native_input_and_padding_focus() {
    let ctx = context();
    let mut gui = Dgui::new();
    let clicks = Cell::new(0);
    let parent_clicks = Cell::new(0);
    let focused = Cell::new(0);
    let blurred = Cell::new(0);
    let handle = Cell::new(None);
    fn build<'a>(
        ui: &mut Ui<'_, 'a>,
        clicks: &'a Cell<i32>,
        parent_clicks: &'a Cell<i32>,
        focused: &'a Cell<i32>,
        blurred: &'a Cell<i32>,
        handle: &Cell<Option<State<String>>>,
    ) {
        let state = ui.state("text", String::new);
        handle.set(Some(state));
        ui.add(
            Frame::new()
                .padding(10.0)
                .width(300.0)
                .height(130.0)
                .on_click(move || parent_clicks.set(parent_clicks.get() + 1))
                .children(move |ui| {
                    ui.add(
                        text_input(state)
                            .width(200.0)
                            .on_click(move || clicks.set(clicks.get() + 1))
                            .on_focus(move || focused.set(focused.get() + 1))
                            .on_blur(move || blurred.set(blurred.get() + 1)),
                    )
                }),
        );
    }
    // References survive in child-build closures, just like Copy state handles.
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        build(ui, &clicks, &parent_clicks, &focused, &blurred, &handle)
    });
    let editor = gui.last_layout[2];
    let padding_pos = editor.1.min + egui::vec2(2.0, 2.0);
    for pressed in [true, false] {
        run(
            &ctx,
            &mut gui,
            [400.0, 300.0],
            pointer(padding_pos, pressed),
            |ui| build(ui, &clicks, &parent_clicks, &focused, &blurred, &handle),
        );
    }
    assert_eq!(ctx.memory(|m| m.focused()), Some(editor.0));
    assert_eq!(clicks.get(), 1);
    run(
        &ctx,
        &mut gui,
        [400.0, 300.0],
        vec![
            key(egui::Key::Space),
            egui::Event::Text("hello world".into()),
        ],
        |ui| build(ui, &clicks, &parent_clicks, &focused, &blurred, &handle),
    );
    assert_eq!(handle.get().unwrap().get(), "hello world");
    assert_eq!(clicks.get(), 1, "typing must not activate a frame click");
    for pressed in [true, false] {
        run(
            &ctx,
            &mut gui,
            [400.0, 300.0],
            pointer(editor.1.center(), pressed),
            |ui| build(ui, &clicks, &parent_clicks, &focused, &blurred, &handle),
        );
    }
    assert_eq!(clicks.get(), 2);
    assert_eq!(parent_clicks.get(), 0);
    for pressed in [true, false] {
        run(
            &ctx,
            &mut gui,
            [400.0, 300.0],
            pointer(egui::pos2(3.0, 3.0), pressed),
            |ui| build(ui, &clicks, &parent_clicks, &focused, &blurred, &handle),
        );
    }
    assert_eq!(parent_clicks.get(), 1);
    assert_eq!(focused.get(), 1);
    assert_eq!(blurred.get(), 1);
}

#[test]
fn rebuilt_canvases_use_current_intrinsic_sizes_and_callbacks() {
    let ctx = context();
    let mut gui = Dgui::new();
    let painted = Cell::new((0, egui::Vec2::ZERO));
    let responded = Cell::new(0);

    for (generation, height) in [20.0, 40.0, 40.0, 10.0].into_iter().enumerate() {
        run(&ctx, &mut gui, [200.0, 200.0], vec![], |ui| {
            ui.add(
                Frame::canvas(
                    move |_, _| [80.0, height],
                    |canvas| painted.set((generation, canvas.content_rect.size())),
                )
                .width(80.0)
                .shrink(0.0)
                .on_response(|_| responded.set(generation)),
            );
        });

        assert_eq!(painted.get(), (generation, egui::vec2(80.0, height)));
        assert_eq!(responded.get(), generation);
    }
}

#[test]
fn flex_basis_auto_minimum_and_clipping_have_css_sizing() {
    let ctx = context();
    let mut gui = Dgui::new();
    for (minimum, overflow, expected) in [
        (Length::Auto, Overflow::Visible, 80.0),
        (Length::Auto, Overflow::Clip, 80.0),
        (Length::Px(0.0), Overflow::Visible, 50.0),
        (Length::Auto, Overflow::Hidden, 50.0),
    ] {
        run(&ctx, &mut gui, [100.0, 100.0], vec![], |ui| {
            ui.add(Frame::new().children(|ui| {
                ui.add(
                    Frame::canvas(|_, _| [80.0, 20.0], |_| {})
                        .basis(0.0)
                        .grow(1.0)
                        .min_width(minimum)
                        .overflow(overflow),
                );
                ui.add(Frame::new().width(50.0).shrink(0.0));
            }));
        });
        near(gui.last_layout[2].1.width(), expected);
        near(gui.last_layout[3].1.left(), expected);
    }
}

#[test]
fn box_sizing_edges_auto_margins_and_self_alignment_compose() {
    for (sizing, width, height) in [
        (BoxSizing::BorderBox, 60.0, 40.0),
        (BoxSizing::ContentBox, 80.0, 50.0),
    ] {
        let mut gui = Dgui::new();
        run(&context(), &mut gui, [200.0, 100.0], vec![], |ui| {
            ui.add(Frame::new().height(100.0).children(|ui| {
                ui.add(
                    Frame::new()
                        .width(60.0)
                        .height(40.0)
                        .padding_edges([2.0, 6.0, 4.0, 10.0])
                        .border(2.0, Color::rgb(0, 0, 0))
                        .box_sizing(sizing)
                        .margin_left(Length::Auto)
                        .align_self(Some(Align::End)),
                );
            }));
        });
        let rect = gui.last_layout[2].1;
        near(rect.width(), width);
        near(rect.height(), height);
        near(rect.right(), 200.0);
        near(rect.bottom(), 100.0);
    }
}

#[test]
fn wrapped_lines_use_independent_gaps_and_content_alignment() {
    let mut gui = Dgui::new();
    run(&context(), &mut gui, [100.0, 100.0], vec![], |ui| {
        ui.add(
            Frame::new()
                .height(100.0)
                .wrap(true)
                .row_gap(10.0)
                .column_gap(20.0)
                .align_content(AlignContent::End)
                .children(|ui| {
                    for _ in 0..3 {
                        ui.add(Frame::new().width(40.0).height(20.0));
                    }
                }),
        );
    });
    near(gui.last_layout[2].1.top(), 50.0);
    near(gui.last_layout[3].1.left(), 60.0);
    near(gui.last_layout[4].1.top(), 80.0);
}

#[test]
fn visible_overflow_remains_interactive_until_an_ancestor_clips() {
    for (overflow, expected) in [(Overflow::Visible, 1), (Overflow::Clip, 0)] {
        let ctx = context();
        let mut gui = Dgui::new();
        let clicks = Cell::new(0);
        for events in [
            vec![],
            pointer(egui::pos2(80.0, 10.0), true),
            pointer(egui::pos2(80.0, 10.0), false),
        ] {
            run(&ctx, &mut gui, [200.0, 100.0], events, |ui| {
                ui.add(
                    Frame::new()
                        .width(40.0)
                        .height(40.0)
                        .overflow(overflow)
                        .children(|ui| {
                            ui.add(
                                Frame::new()
                                    .width(100.0)
                                    .height(30.0)
                                    .shrink(0.0)
                                    .on_click(|| clicks.set(clicks.get() + 1)),
                            );
                        }),
                );
            });
        }
        assert_eq!(clicks.get(), expected);
    }
}

#[test]
fn text_geometry_tracks_content_styles_scale_and_replaced_fonts() {
    let ctx = context();
    let mut gui = Dgui::new();
    let draw = |gui: &mut Dgui, text: &str| {
        run(&ctx, gui, [200.0, 300.0], vec![], |ui| {
            ui.add(Text::new(text).frame().width(90.0));
        });
        gui.last_layout[1].1.size()
    };
    let check = |gui: &mut Dgui, text: &str| {
        let actual = draw(gui, text);
        let expected = draw(&mut Dgui::new(), text);
        assert_eq!(actual, expected);
    };

    check(&mut gui, "alpha beta");
    check(&mut gui, "alpha beta");
    check(&mut gui, "alpha beta gamma delta");

    ctx.all_styles_mut(|style| {
        style
            .text_styles
            .get_mut(&egui::TextStyle::Body)
            .unwrap()
            .size = 22.0;
    });
    check(&mut gui, "alpha beta gamma delta");
    ctx.set_pixels_per_point(1.25);
    check(&mut gui, "alpha beta gamma delta");

    let mut definitions = ctx.fonts(|fonts| fonts.definitions().clone());
    let proportional = definitions.families[&egui::FontFamily::Proportional][0].clone();
    let monospace = &definitions.families[&egui::FontFamily::Monospace][0];
    definitions
        .font_data
        .insert(proportional, definitions.font_data[monospace].clone());
    ctx.set_fonts(definitions);
    check(&mut gui, "alpha beta gamma delta");
}

#[test]
fn response_observers_compose_on_disabled_controls() {
    let ctx = context();
    let mut gui = Dgui::new();
    let calls = std::cell::RefCell::new(Vec::new());
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        ui.add(
            Frame::text("Waiting")
                .enabled(false)
                .on_response(|response| {
                    assert!(!response.enabled());
                    calls.borrow_mut().push(1);
                })
                .on_response(|_| calls.borrow_mut().push(2))
                .on_response(|_| calls.borrow_mut().push(3)),
        );
    });
    assert_eq!(*calls.borrow(), [1, 2, 3]);
}

#[test]
fn portal_does_not_affect_parent_layout_and_borrows_state_read() {
    let ctx = context();
    let mut gui = Dgui::new();
    let button_rect = Cell::new(Rect::NOTHING);

    for step in 0..5 {
        let events = match step {
            2 => pointer(button_rect.get().center(), true),
            3 => pointer(button_rect.get().center(), false),
            _ => vec![],
        };
        run(&ctx, &mut gui, [400.0, 300.0], events, |ui| {
            let label = ui.state("label", || "before".to_owned());
            let read = label.read();
            let borrowed: &str = &read;
            ui.frame(Style::column().gap(20.0), |ui| {
                ui.add(Frame::new().height(30.0).shrink(0.0));
                ui.portal(
                    Style::column()
                        .width(Length::Percent(1.0))
                        .height(Length::Percent(1.0)),
                    |ctx, portal| {
                        egui::Area::new(egui::Id::new("test_portal"))
                            .fixed_pos(egui::pos2(120.0, 40.0))
                            .fade_in(false)
                            .show(ctx, |host| {
                                host.set_min_size(egui::vec2(160.0, 80.0));
                                host.set_max_size(egui::vec2(160.0, 80.0));
                                portal.show(host);
                            });
                    },
                    |ui| {
                        ui.add(
                            Frame::text(borrowed)
                                .height(40.0)
                                .on_response(|r| button_rect.set(r.rect))
                                .on_click(move || label.set("after".to_owned())),
                        );
                    },
                );
                ui.add(Frame::new().height(30.0).shrink(0.0));
            });
        });
        // Two 30px items with one 20px gap: the portal adds no layout node or gap.
        assert_eq!(gui.last_layout[2].1.top(), 0.0);
        assert_eq!(gui.last_layout[3].1.top(), 50.0);
    }

    let final_value = Cell::new(String::new());
    run(&ctx, &mut gui, [400.0, 300.0], vec![], |ui| {
        let label = ui.state("label", || "unexpected".to_owned());
        final_value.set(label.get());
    });
    assert_eq!(final_value.into_inner(), "after");
}

#[test]
fn skipping_portal_show_suppresses_callbacks_and_nested_portals() {
    let ctx = context();
    let mut gui = Dgui::new();
    let outer_clicked = Cell::new(false);
    let nested_drawn = Cell::new(false);

    for events in [
        vec![],
        pointer(egui::pos2(140.0, 60.0), true),
        pointer(egui::pos2(140.0, 60.0), false),
    ] {
        run(&ctx, &mut gui, [400.0, 300.0], events, |ui| {
            ui.portal(
                Style::column(),
                |_ctx, _portal| {
                    // Intentionally drop without calling `portal.show(...)`.
                },
                |ui| {
                    ui.add(
                        Frame::new()
                            .width(200.0)
                            .height(200.0)
                            .on_click(|| outer_clicked.set(true)),
                    );
                    ui.portal(
                        Style::column(),
                        |_ctx, _portal| nested_drawn.set(true),
                        |ui| {
                            ui.add(Frame::text("Nested"));
                        },
                    );
                },
            );
        });
    }

    assert!(!outer_clicked.get());
    assert!(!nested_drawn.get());
}

#[test]
fn unmounting_portal_scope_cancels_tasks_and_drops_state() {
    let ctx = context();
    let mut gui = Dgui::new();
    let dropped = Arc::new(AtomicUsize::new(0));
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mount = |gui: &mut Dgui, open: bool| {
        let dropped = dropped.clone();
        run(&ctx, gui, [400.0, 300.0], vec![], |ui| {
            if open {
                ui.portal(
                    Style::column(),
                    |ctx, portal| {
                        egui::Area::new(egui::Id::new("scoped_portal"))
                            .fixed_pos(egui::pos2(50.0, 50.0))
                            .show(ctx, |host| {
                                host.set_min_size(egui::vec2(100.0, 60.0));
                                host.set_max_size(egui::vec2(100.0, 60.0));
                                portal.show(host);
                            });
                    },
                    |ui| {
                        ui.scope("modal", |ui| {
                            let _guard = ui.state("guard", || DropCounter(dropped.clone()));
                            let task_drop = DropCounter(dropped.clone());
                            ui.tasks().spawn_once("pending", move || async move {
                                let _keep = task_drop;
                                std::future::pending::<()>().await;
                            });
                            ui.add(Frame::text("Open"));
                        });
                    },
                );
            }
        });
    };

    mount(&mut gui, true);
    assert_eq!(dropped.load(Ordering::SeqCst), 0);
    mount(&mut gui, false);
    mount(&mut gui, false);
    assert_eq!(dropped.load(Ordering::SeqCst), 2);
}
