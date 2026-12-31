// SPDX-License-Identifier: MIT OR Apache-2.0
struct Params {
    uv_origin:vec4<f32>,
    uv_y:vec4<f32>,
    colour:vec4<f32>,
};
struct Vertex { @builtin(position) pos:vec4<f32>, @location(0) uv:vec2<f32> };
@group(0) @binding(0) var y_plane:texture_2d<f32>;
@group(0) @binding(1) var u_plane:texture_2d<f32>;
@group(0) @binding(2) var v_plane:texture_2d<f32>;
@group(0) @binding(3) var linear_sampler:sampler;
@group(0) @binding(4) var<uniform> params:Params;

@vertex fn vs(@builtin(vertex_index) i:u32)->Vertex {
    let xy=vec2<f32>(f32((i<<1u)&2u),f32(i&2u));
    let s=vec2<f32>(xy.x,1.0-xy.y);
    var out:Vertex;
    out.pos=vec4<f32>(xy*2.0-1.0,0.0,1.0);
    out.uv=params.uv_origin.xy+params.uv_origin.zw*s.x+params.uv_y.xy*s.y;
    return out;
}

// The layer target takes gamma-encoded RGB. Expand studio range before
// applying the stream's luma coefficients.
@fragment fn fs(in:Vertex)->@location(0) vec4<f32> {
    let kr=params.colour.x;
    let kb=params.colour.y;
    let limited=params.colour.z;
    let alpha=params.colour.w;
    let y=(textureSample(y_plane,linear_sampler,in.uv).r*255.0-16.0*limited)/(255.0-36.0*limited);
    let cb=(textureSample(u_plane,linear_sampler,in.uv).r*255.0-128.0)/(255.0-31.0*limited);
    let cr=(textureSample(v_plane,linear_sampler,in.uv).r*255.0-128.0)/(255.0-31.0*limited);
    let r=y+2.0*(1.0-kr)*cr;
    let b=y+2.0*(1.0-kb)*cb;
    let g=(y-kr*r-kb*b)/(1.0-kr-kb);
    return vec4<f32>(clamp(vec3<f32>(r,g,b),vec3<f32>(0.0),vec3<f32>(1.0))*alpha,alpha);
}
