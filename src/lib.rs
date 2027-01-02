use frame::{deserialize_in_frame,serialize_out_frame,Frame,Operational,FrameError};
use hidapi::{HidApi, HidDevice};
use std::time::Duration;

pub use error::OpenDP100Error;
pub use opcode::OpCode;

pub use data::{OutputState,BasicInfo,SystemInfo,DeviceInfo,BasicSet,OperationResult};

mod frame;
mod opcode;
mod error;
mod data;

const VID: u16 = 0x2e3c;
const PID: u16 = 0xaf01;
const READ_TIME_OUT_MS : i32 =200;
// The DP100 acknowledges a write of the settings before the output follows. Reading the
// settings (op code 0x35) in the 10 to 20 ms after it cancels the change: they read back as
// written, but the output stays on, or at its former voltage.
const SETTLE_TIME : Duration = Duration::from_millis(100);

// What a write of the settings applies, in the high bits of its index
const WRITE_OUTPUT : u8 = 0x20; // voltage, current and on/off; the protections are ignored
const WRITE_PRESET : u8 = 0x40; // the preset, with its protections, which apply at once
const WRITE_SWITCH : u8 = 0xa0;

pub struct OpenDP100{
    hid_device:HidDevice,
}
macro_rules! session_impl {
    ($self:expr,$op_code:pat,$req:expr,$res:ident)=>{
        {
            let mut retry = 0;
            let response_res = loop{
                let frame = $self.session($req)?;

                match frame.op_code {
                    $op_code => {
                        break $res::from_data(frame.data());
                    }
                    _ => {
                        if retry == 3{
                            break Err(FrameError::InvalidOpCode);
                        }else{
                            retry = retry + 1;
                            continue;
                        }
                    }
                }
            };

            match response_res{
                Ok(response) => {
                    Ok(response)
                }
                Err(_)=>{
                    Err(OpenDP100Error::DEVICE)
                }
            }
        }
    }
}


impl OpenDP100{
    pub fn device_count() -> Result<usize,OpenDP100Error>{
        let api_res = HidApi::new();
        if api_res.is_err(){
            return Err(OpenDP100Error::DRIVER);
        }

        let mut count = 0;
        let api = api_res.unwrap();
        for device in api.device_list() {
            if device.vendor_id() == VID && device.product_id() == PID{
                count = count + 1;
            }
        }
        Ok(count)
    }

    pub fn new(device_idx:usize) -> Option<Self>{
        let api = HidApi::new().ok()?;
        let mut count = 0;
        let mut device_info = None;

        for device in api.device_list() {
            if device.vendor_id() == VID && device.product_id() == PID{
                if count == device_idx{
                    device_info = Some(device.clone());
                }
                count = count + 1;
            }
        }

        let device = device_info?.open_device(&api).ok()?;

        Some(Self{
            hid_device : device
        })
    }
    fn write(&self,buff:&[u8]) -> Result<(),OpenDP100Error>{
        match self.hid_device.write(&buff){
            Ok(_)=>{
                Ok(())
            }
            Err(_)=>{
                Err(OpenDP100Error::DEVICE)
            }
        }
    }

    fn read(&self,buff:&mut [u8]) -> Result<usize,OpenDP100Error>{
        match self.hid_device.read_timeout(buff,READ_TIME_OUT_MS){
            Ok(size)=>{
                Ok(size)
            }
            Err(_)=>{
                Err(OpenDP100Error::DEVICE)
            }
        }
    }
    
    fn session(&self,request:&Frame) -> Result<Frame,OpenDP100Error>{
        // drop reports left over from a timed out request or from another program
        // polling the same device, or they would be taken for our response
        let mut stale = [0u8;64];
        while matches!(self.hid_device.read_timeout(&mut stale,0), Ok(size) if size > 0) {}

        // write request
        let mut output = [0u8;64];
        serialize_out_frame(request, &mut output );
        // print!("Write:");
        // for d in output{
        //     print!("{:02x}",d);
        // }
        // println!();
        self.write(&output)?;


        // read response
        let mut frame = Frame::empty();
        let mut input = [0u8;64];
        self.read(&mut input)?;

        // print!("Read:");
        // for d in input{
        //     print!("{:02x}",d);
        // }
        // println!();

        let res = deserialize_in_frame(&input, &mut frame);
        if res.is_err(){
            return Err(OpenDP100Error::DEVICE);
        }

        Ok(frame)
    }

    pub fn device_info(&self)->Result<DeviceInfo,OpenDP100Error>{
        let req = Frame::new(OpCode::DeviceInfo, &[0u8;0]);
        session_impl!(self,OpCode::DeviceInfo,&req,DeviceInfo)
    }
    
    pub fn basic_info(&self)->Result<BasicInfo,OpenDP100Error>{
        let req = Frame::new(OpCode::BasicInfo, &[0u8;0]);
        session_impl!(self,OpCode::BasicInfo,&req,BasicInfo)
    }

    pub fn sys_info(&self)->Result<SystemInfo,OpenDP100Error>{
        let req = Frame::new(OpCode::SystemInfo, &[0u8;0]);
        session_impl!(self,OpCode::SystemInfo,&req,SystemInfo)
    }

    pub fn basic_set(&self,idx:usize)->Result<BasicSet,OpenDP100Error>{
        if idx>10{
            return Err(OpenDP100Error::INVALID_PARAM);
        }
        let req = Frame::new(OpCode::BasicSet, &[idx as u8;1]);
        session_impl!(self,OpCode::BasicSet,&req,BasicSet)
    }

    pub fn current_basic_set(&self)->Result<BasicSet,OpenDP100Error>{
        let req = Frame::new(OpCode::BasicSet, &[0x80u8;1]);
        session_impl!(self,OpCode::BasicSet,&req,BasicSet)
    }

    /// Sets the voltage, the current and on/off. The DP100 ignores the protections here, see
    /// `update_protections`.
    pub fn update_basic_set(&self,set_req:&BasicSet,switch:bool)->Result<(),OpenDP100Error>{
        self.write_basic_set(set_req, if switch {WRITE_SWITCH} else {WRITE_OUTPUT})
    }

    /// Sets the protections, and saves the whole of `set_req` as its preset. The other values
    /// must be the present ones: they are stored without reaching the output.
    pub fn update_protections(&self,set_req:&BasicSet)->Result<(),OpenDP100Error>{
        self.write_basic_set(set_req, WRITE_PRESET)
    }

    fn write_basic_set(&self,set_req:&BasicSet,flag:u8)->Result<(),OpenDP100Error>{
        let mut set = (*set_req).clone();
        set.index = flag + set.index;

        let req: Frame = Frame::new(OpCode::BasicSet, &set.to_data());
        let r = session_impl!(self,OpCode::BasicSet,&req,OperationResult);
        std::thread::sleep(SETTLE_TIME);

        match r {
            Ok(ok) => {
                match ok.result {
                    data::OpResult::Success=>{
                        Ok(())
                    }
                    _=>{
                        Err(OpenDP100Error::DEVICE)
                    }
                } 
            }
            Err(e)=>{
                Err(e)
            }
        }
    }

}

/** High level api */
impl OpenDP100 {
    
    pub fn set_output_on(&self,on:OutputState) -> Result<(),OpenDP100Error>{
        let mut basic_set = self.current_basic_set()?;
        if basic_set.state == on{
            return Ok(())
        }
        basic_set.state = on;
        self.update_basic_set(&basic_set, false)?;
        Ok(())
    }
    
    /// Applies all of `set`, protections included, to the active settings.
    pub fn apply(&self,set:&BasicSet) -> Result<(),OpenDP100Error>{
        let now = self.current_basic_set()?;
        let (before, after) = protection_writes(&now, set);
        if let Some(protections) = before {
            self.update_protections(&protections)?;
        }
        self.update_basic_set(set, false)?;
        if let Some(protections) = after {
            self.update_protections(&protections)?;
        }
        Ok(())
    }

    pub fn switch_config(&self,idx:usize) -> Result<(),OpenDP100Error>{
        let config_set = self.basic_set(idx)?;
        self.update_basic_set(&config_set, true)?;
        Ok(())
    }

}

/// The writes of the protections to do before and after the one of the output, so that a
/// protection never trips on the way from `now` to `set`.
fn protection_writes(now:&BasicSet,set:&BasicSet) -> (Option<BasicSet>,Option<BasicSet>){
    let mut raised = now.clone();
    raised.ovp_set = now.ovp_set.max(set.ovp_set);
    raised.ocp_set = now.ocp_set.max(set.ocp_set);

    let differ = |a:&BasicSet,b:&BasicSet| a.ovp_set != b.ovp_set || a.ocp_set != b.ocp_set;
    let after = if differ(&raised, set) {Some(set.clone())} else {None};
    let before = if differ(now, &raised) {Some(raised)} else {None};
    (before, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(vo_set:u16,ovp_set:u16,ocp_set:u16) -> BasicSet {
        BasicSet { index: 0, state: OutputState::On, vo_set, io_set: 100, ovp_set, ocp_set }
    }

    #[test]
    fn protections_are_not_written_when_unchanged() {
        let (before, after) = protection_writes(&set(3000, 5000, 1000), &set(4000, 5000, 1000));
        assert!(before.is_none() && after.is_none());
    }

    #[test]
    fn protections_are_raised_before_the_output_and_lowered_after() {
        // the voltage goes up, the other protection goes down
        let (before, after) = protection_writes(&set(3000, 5000, 1000), &set(12000, 15000, 500));
        let before = before.unwrap();
        assert_eq!((before.vo_set, before.ovp_set, before.ocp_set), (3000, 15000, 1000));
        let after = after.unwrap();
        assert_eq!((after.vo_set, after.ovp_set, after.ocp_set), (12000, 15000, 500));

        let (before, after) = protection_writes(&set(12000, 15000, 1000), &set(3000, 5000, 1000));
        assert!(before.is_none());
        assert_eq!(after.unwrap().vo_set, 3000);
    }
}
