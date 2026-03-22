use criterion::{criterion_group, criterion_main, Criterion};
use liquid_nif::fastmap::new_index_map;
use liquid_nif::runtime::context::Context;
use liquid_nif::runtime::evaluator;
use liquid_nif::value::Value;
use std::hint::black_box;
use std::sync::Arc;

fn make_assigns(pairs: &[(&str, Value)]) -> liquid_nif::fastmap::IndexMap<String, Value> {
    let mut map = new_index_map();
    for (k, v) in pairs {
        map.insert(k.to_string(), v.clone());
    }
    map
}

fn bench_render(c: &mut Criterion) {
    // Pre-parse templates once; bench render-only path
    let for100_nodes =
        Arc::from(liquid_nif::parser::parse("{% for i in (1..100) %}{{ i }}{% endfor %}").unwrap());
    let nested_nodes = Arc::from(
        liquid_nif::parser::parse(
            "{% for i in (1..10) %}{% for j in (1..10) %}{{ i }}.{{ j }} {% endfor %}{% endfor %}",
        )
        .unwrap(),
    );
    let filter_chain_nodes = Arc::from(
        liquid_nif::parser::parse("{{ name | upcase | prepend: 'Hi ' | append: '!' }}").unwrap(),
    );
    let assign_nodes = Arc::from(
        liquid_nif::parser::parse(
            "{% assign x = 'hello' %}{% capture y %}{{ x | upcase }}{% endcapture %}{{ y }}",
        )
        .unwrap(),
    );
    let assigns_10_src = (1..=10)
        .map(|i| format!("{{% assign v{i} = {i} %}}"))
        .collect::<Vec<_>>()
        .join("")
        + "{{ v10 }}";
    let assigns10_nodes = Arc::from(liquid_nif::parser::parse(&assigns_10_src).unwrap());

    // Object iteration template
    let obj_iter_nodes = Arc::from(
        liquid_nif::parser::parse("{% for kv in obj %}{{ kv[0] }}={{ kv[1] }} {% endfor %}")
            .unwrap(),
    );

    // Sort filter template
    let sort_nodes =
        Arc::from(liquid_nif::parser::parse("{{ items | sort | reverse | first }}").unwrap());

    let name_val = Value::String("world".to_string());
    let items_val = Value::Array(Arc::from((1i64..=100).map(Value::Int).collect::<Vec<_>>()));

    // Object with 20 entries
    let mut obj_map = liquid_nif::fastmap::new_index_map();
    for i in 0..20usize {
        obj_map.insert(format!("key{i}"), Value::Int(i as i64));
    }
    let obj_val = Value::Object(Arc::new(obj_map));

    let mut group = c.benchmark_group("render_only");

    group.bench_function("for_loop_100", |b| {
        b.iter(|| {
            let mut ctx = Context::new(new_index_map(), None, false);
            black_box(evaluator::render(black_box(&for100_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("nested_for_10x10", |b| {
        b.iter(|| {
            let mut ctx = Context::new(new_index_map(), None, false);
            black_box(evaluator::render(black_box(&nested_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("filter_chain", |b| {
        b.iter(|| {
            let assigns = make_assigns(&[("name", name_val.clone())]);
            let mut ctx = Context::new(assigns, None, false);
            black_box(evaluator::render(black_box(&filter_chain_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("assign_capture", |b| {
        b.iter(|| {
            let mut ctx = Context::new(new_index_map(), None, false);
            black_box(evaluator::render(black_box(&assign_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("10_assigns", |b| {
        b.iter(|| {
            let mut ctx = Context::new(new_index_map(), None, false);
            black_box(evaluator::render(black_box(&assigns10_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("object_iteration_20_keys", |b| {
        b.iter(|| {
            let assigns = make_assigns(&[("obj", obj_val.clone())]);
            let mut ctx = Context::new(assigns, None, false);
            black_box(evaluator::render(black_box(&obj_iter_nodes), &mut ctx).unwrap())
        })
    });

    group.bench_function("sort_100_ints", |b| {
        b.iter(|| {
            let assigns = make_assigns(&[("items", items_val.clone())]);
            let mut ctx = Context::new(assigns, None, false);
            black_box(evaluator::render(black_box(&sort_nodes), &mut ctx).unwrap())
        })
    });

    group.finish();
}

criterion_group!(benches, bench_render);
criterion_main!(benches);
