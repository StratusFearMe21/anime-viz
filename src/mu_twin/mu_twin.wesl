import bevy_sprite_render::mesh2d::functions as mesh_functions;

struct Field {
    lobes: array<vec4<f32>, 24>,
    palette_a: vec4<f32>, palette_b: vec4<f32>, theme: array<vec4<f32>, 3>, next_theme: array<vec4<f32>, 3>, optics: vec4<f32>, star: vec4<f32>, wipe_color: vec4<f32>, grid: vec4<f32>, params: vec4<f32>,
};
struct Lamp { geometry: vec4<f32>, axis: vec4<f32>, color: vec4<f32>, };
@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> field: Field;
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var<storage, read> lights: array<Lamp>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var<storage, read> tiles: array<u32>;
struct Vertex { @builtin(instance_index) instance: u32, @location(0) position: vec3<f32>, };
struct Pixel { @builtin(position) clip: vec4<f32>, @location(0) point: vec2<f32>, };
@vertex fn vertex(v: Vertex) -> Pixel {
    let m=mesh_functions::get_world_from_local(v.instance);
    let world=mesh_functions::mesh2d_position_local_to_world(m,vec4(v.position,1.0));
    return Pixel(mesh_functions::mesh2d_position_world_to_clip(world), v.position.xy*field.grid.xy);
}

fn body(p: vec2<f32>) -> vec3<f32> {
    var d=0.0; var grad=vec2(0.0);
    for(var i=0u;i<u32(field.params.x);i+=1u){
        let l=field.lobes[i]; let delta=(p-l.xy)/l.z;
        let w=exp(-1.4*dot(delta,delta))*l.w; d+=w; grad+=delta*w;
    }
    let skin=smoothstep(0.23,0.88,d);
    let alpha=clamp((0.76*skin+min(0.15,d*d*0.10))*field.palette_a.a,0.0,1.0);
    let blend=clamp(0.4+grad.x*0.3+sin(field.palette_b.a*0.4)*0.15,0.0,1.0);
    let shade=0.35+0.38*clamp(d/1.7,0.0,1.0);
    let spec=0.26*pow(max(0.0, (dot(grad,vec2(-0.5,0.7))+0.18)/(length(grad)+0.5)),4.0);
    return ((mix(field.palette_a.rgb,field.palette_b.rgb,blend)*0.82+0.10)*shade+spec)*alpha;
}

// Closest arc-length coordinate on the rounded rectangular rim, clockwise
// from its lower left tangent. Only the two ends need separate cap distances.
fn rim_at(l:Lamp, world:vec2<f32>) ->vec3<f32> {
    let unit=min(field.grid.x,field.grid.y);
    let point=world*vec2(1.0,-1.0);
    let half=field.grid.xy*0.5-vec2(unit*0.06);
    let radius=min(unit*0.045,min(half.x,half.y)*0.5);
    let corner=half-vec2(radius);
    let q=abs(point)-corner;
    var d=abs(length(max(q,vec2(0.0)))+min(max(q.x,q.y),0.0)-radius);
    let vertical=2.0*corner.y; let horizontal=2.0*corner.x;
    let quarter=1.5707963*radius;
    let half_lap=vertical+horizontal+2.0*quarter;
    var along=0.0;
    if all(q>vec2(0.0)) {
        let lower=point.y>0.0;
        let right=select(point.x>0.0,point.x<0.0,lower);
        let arc=atan2(q.y,q.x)*radius;
        along=vertical+select(arc,horizontal+2.0*quarter-arc,right)+select(0.0,half_lap,lower);
    } else if q.x>q.y {
        along=select(half_lap+clamp(corner.y+point.y,0.0,vertical),clamp(corner.y-point.y,0.0,vertical),point.x<0.0);
    } else {
        along=vertical+quarter+clamp(corner.x+select(-point.x,point.x,point.y<0.0),0.0,horizontal)+select(0.0,half_lap,point.y>0.0);
    }
    let separation=abs(along-l.axis.x);
    if min(separation,2.0*half_lap-separation)>l.axis.y {
        d=min(distance(world,l.geometry.xy),distance(world,l.geometry.zw));
    }
    let width=l.axis.w;
    let core=1.0-smoothstep(width*0.5-0.55,width*0.5+0.55,d);
    let halo=exp(-d*d/(width*width*1.5))*0.25+exp(-d*d/(width*width*6.0))*0.12;
    let c=l.color.rgb; let energy=max(c.r,max(c.g,c.b));
    return mix(c,vec3(energy),0.60)*core*0.68+c*halo;
}

fn lamp_at(l: Lamp, p: vec2<f32>) -> vec3<f32> {
    if u32(l.axis.z)==5u {return rim_at(l,p);}
    let off=p-l.geometry.xy;
    let q=vec2(dot(off,l.axis.xy),dot(off,vec2(-l.axis.y,l.axis.x)))*l.geometry.zw;
    if any(abs(q)>vec2(1.0)) {return vec3(0.0);}
    let r=length(q); let kind=u32(l.axis.z); let c=l.color.rgb;
    let strength=max(c.r,max(c.g,c.b));
    let tint=c/max(0.001,strength);
    if kind==0u {
        let stops=vec3(1.0-smoothstep(0.0,0.14,r),1.0-smoothstep(0.0,0.46,r),1.0-smoothstep(0.0,1.0,r));
        let alpha=dot(stops,vec3(0.27,0.50,0.23));
        let inner=1.0-smoothstep(0.0,0.52,r);
        return mix(tint,mix(tint,vec3(1.0),0.79),inner*inner)*strength*alpha;
    }
    if kind==1u {
        let a=abs(q);
        let ray=exp(-min(a.x,a.y)*24.0-max(a.x,a.y)*4.2);
        let core=exp(-r*r*22.0);
        let halo=0.10*exp(-r*r*5.5);
        return mix(tint,vec3(1.0),core)*strength*(0.52*ray+0.66*core+halo)*(1.0-smoothstep(0.75,1.0,r));
    }
    if kind==2u {
        return c*exp(-q.y*q.y*4.0)*(1.0-smoothstep(0.6,1.0,abs(q.x)));
    }
    if kind==6u {
        let bend=q.y-0.16*sin(3.8*q.x+0.35)*(1.0-q.x*q.x);
        let d=dot(vec2(q.x,bend),vec2(q.x,bend));
        let mist=0.46*exp(-3.8*d);
        let filament=0.44*exp(-9.0*q.x*q.x-17.0*bend*bend);
        return (c*mist+mix(c,vec3(strength),0.36)*filament)*(1.0-smoothstep(0.68,1.0,r));
    }
    if kind==3u {return c*(exp(-((r-0.62)*(r-0.62)*49.0))*0.74+exp(-r*r*4.0)*0.26);}
    if kind==7u || kind==8u {
        // Analytic distance to a capped arc or a pair of joined strokes.
        // Scale the bright core to at least a pixel in a small comparison pane.
        let folded=vec2(q.x,abs(q.y));
        var d=0.0;
        if kind==7u {
            let tip=vec2(-0.43,0.56);
            let behind=folded.x*tip.y < folded.y*tip.x;
            d=select(abs(r-length(tip)),length(folded-tip),behind);
        } else {
            let tip=vec2(0.58,0.0);
            let segment=vec2(-1.12,0.63);
            let t=clamp(dot(folded-tip,segment)/dot(segment,segment),0.0,1.0);
            d=length(folded-tip-segment*t);
        }
        let core=1.0-smoothstep(0.035,0.055+min(0.18,max(l.geometry.z,l.geometry.w)),d);
        let glow=0.44*exp(-46.0*d*d)*(1.0-smoothstep(0.84,1.0,max(abs(q.x),abs(q.y))));
        return mix(c,vec3(strength),0.45)*core+c*glow;
    }
    return c*(1.0-smoothstep(0.1,1.0,abs(q.x)+abs(q.y)));
}
// Map the source hue around the theme's three stops. Untinted highlights retain
// their original white and the black background stays black.
fn section_color(c:vec3<f32>, reveal:f32) -> vec3<f32> {
    let low=min(c.r,min(c.g,c.b)); let high=max(c.r,max(c.g,c.b)); let chroma=high-low;
    if field.theme[0].a==0.0 || chroma<0.0001 {return c;}
    var hue=(c.g-c.b)/chroma;
    if high==c.g {hue=(c.b-c.r)/chroma+2.0;}
    else if high==c.b {hue=(c.r-c.g)/chroma+4.0;}
    let phase=fract(hue/6.0-0.76)*3.0;
    let i=u32(phase);
    let j=(i+1u)%3u;
    let a=mix(field.theme[i].rgb,field.next_theme[i].rgb,reveal);
    let b=mix(field.theme[j].rgb,field.next_theme[j].rgb,reveal);
    let rgb=mix(a,b,fract(phase));
    return vec3(low)+chroma*rgb;
}
fn transition_at(p:vec2<f32>) -> f32 {
    if field.wipe_color.a<=0.0 {return 0.0;}
    let step=3.14159265/field.star.z;
    let angle=atan2(p.y,p.x)-field.star.w;
    let folded=abs(fract(angle/(2.0*step)+0.5)-0.5)*2.0*step;
    let inner=field.star.y;
    let border=field.star.x*inner*sin(step)/(inner*sin(step-folded)+sin(folded));
    return field.wipe_color.a*(1.0-smoothstep(border-0.65,border+0.65,length(p)));
}
// Return the incoming palette coverage and the glow carried by its leading edge.
// Work in pane coordinates so a ribbon crosses the complete portrait or landscape view.
fn palette_wave(p:vec2<f32>) -> vec2<f32> {
    if field.params.w==0.0 {return vec2(0.0);}
    let q=p/field.grid.xy;
    let phase=field.palette_b.a;
    let time=smoothstep(0.0,1.0,field.params.z);
    var path=length(vec2(abs(q.x)-0.13,q.y+0.06)*vec2(1.15,1.0));
    path+=0.028*sin(12.0*q.y+phase)*cos(8.0*q.x)+0.012*cos(18.0*q.x-0.6*phase);
    if field.optics.w>0.5 {
        path=0.36+q.y*0.68+0.12*sin(6.0*q.x+1.4*time+0.3*phase)+0.045*cos(10.0*q.x-4.0*q.y);
    }
    let distance=mix(-0.21,1.08,time)-path;
    let reveal=smoothstep(-0.12,0.12,distance);
    let ridge=exp(-distance*distance*220.0)+0.25*exp(-distance*distance*45.0);
    return vec2(reveal,ridge*sin(3.14159265*time));
}
@fragment fn fragment(v: Pixel) -> @location(0) vec4<f32>{
    let p=v.point;
    let cell=vec2<u32>(max(vec2(0.0),floor((p+field.grid.xy*0.5)/field.grid.z)));
    let slot=cell.y*u32(field.grid.w)+cell.x;
    let uv=p*field.params.y;
    let wave=palette_wave(p);
    let field_transmission=(1.0-0.707107*body(uv))*(1.0-0.707107*body(vec2(-uv.x,uv.y)));
    let fog=section_color(1.0-pow(clamp(field_transmission,vec3(0.0),vec3(1.0)),vec3(1.32)),wave.x);
    let fog_light=max(fog.r,max(fog.g,fog.b));
    let veil=mix(field.theme[1].rgb,field.next_theme[1].rgb,wave.x);
    let back=clamp(fog*field.optics.x+veil*wave.y*(0.11+0.25*fog_light),vec3(0.0),vec3(1.0));
    var transmission=vec3(1.0);
    for(var i=tiles[slot];i<tiles[slot+1u];i+=1u){
        transmission*=1.0-clamp(lamp_at(lights[tiles[i]],p),vec3(0.0),vec3(0.999));
    }
    let lights=1.0-pow(clamp(transmission,vec3(0.0),vec3(1.0)),vec3(1.32*field.optics.y));
    var themed=section_color(lights,wave.x);
    if field.optics.z<1.0 {
        let source_peak=max(lights.r,max(lights.g,lights.b));
        let tint_peak=max(themed.r,max(themed.g,themed.b));
        themed*=source_peak/max(0.001,tint_peak);
    }
    let front=mix(lights,themed,field.optics.z);
    let c=1.0-(1.0-back)*(1.0-front);
    let linear=select(c/12.92,pow((c+0.055)/1.055,vec3(2.4)),c>vec3(0.04045));
    return vec4(mix(linear,field.wipe_color.rgb,transition_at(p)),1.0);
}
